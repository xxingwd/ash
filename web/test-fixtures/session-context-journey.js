import assert from 'node:assert/strict';

const publicText = '项目指令已更新';

export async function contextJourney({ page, requests, frames, resultFor, ask, disconnect }) {
  const opening = resultFor(1, 'watch/open', 'session');
  const scope = { session_id: opening.state.session.id, branch_id: opening.state.session.selected_branch_id };
  const events = () => frames.flatMap(({ frame }) => frame.params?.events ?? []);
  await page.evaluate(() => window.fixture.sendText('initialize workspace'));
  await page.getByText('Workspace initialized.', { exact: true }).waitFor();
  await page.waitForFunction(() => window.fixture.idle());
  assert.equal(events().filter(({ type }) => type === 'context.added').length, 0);
  assert.equal(await page.locator('[data-process-group]').count(), 0);
  const initial = events()
    .filter(({ type }) => type === 'message.added' || type === 'message.ended')
    .map(({ item }) => item);
  assert.equal(initial.length, 2);
  await page.evaluate(() => window.fixture.sendText('observe workspace'));
  const label = page.getByText(publicText, { exact: true });
  await label.waitFor();
  const [, input, context] = events().filter(
    ({ type }) => type === 'message.added' || type === 'context.added',
  );
  const { id, position } = context.item;
  assert.deepEqual(context, {
    type: 'context.added',
    item: { kind: 'context', id, position, text: publicText },
  });
  const row = page.locator(`[data-item="${id}"]`);
  assert.equal(await row.textContent(), publicText);
  assert.equal(await row.locator('a, button, [role=button], [tabindex]').count(), 0);
  assert.equal(await label.count(), 1);
  const userInput = page.locator(`[data-item="${input.item.id}"]`).getByLabel('输入消息');
  await userInput.focus();
  await userInput.evaluate((node) => {
    window.savedInput = node;
  });
  const fixed = await page.evaluate((through) => window.fixture.readHistory(through), position);
  assert.deepEqual(fixed.items, [...initial, input.item, context.item]);
  assert.equal(fixed.through, position);
  assert.equal(fixed.more, false);

  // Recover a real answer which settled after closing the first watch. The
  // already covered Context should not be reread or remounted.
  assert.equal(await page.evaluate((id) => window.fixture.closeDetail(id), opening.watch_id), null);
  await ask('settle', { session_id: scope.session_id });
  const reply = page.getByText('Workspace observed.', { exact: true });
  assert.equal(await reply.count(), 0);
  await disconnect(1);
  await page.evaluate(() => window.fixture.connect());
  await reply.waitFor();
  assert.equal(resultFor(1, 'initialize').instance_id, resultFor(2, 'initialize').instance_id);
  const reopened = resultFor(2, 'watch/open', 'session');
  assert.deepEqual(reopened.live_items, []);
  assert.deepEqual(
    requests
      .filter(({ socket, call }) => socket === 2 && call.method === 'session/history')
      .map(({ call }) => call.params),
    [{ ...scope, after: position, through: reopened.state.history_head }],
  );
  const recovered = resultFor(2, 'session/history');
  assert.equal(recovered.items.length, 1);
  assert.equal(recovered.items[0].content[0].text, 'Workspace observed.');
  assert.equal(
    await userInput.evaluate((node) => node === window.savedInput && node === document.activeElement),
    true,
  );
  const process = page.locator(`[data-process-group="${id}"]`).getByRole('button').first();
  assert.equal(await process.getAttribute('aria-expanded'), 'false');
  await process.click();
  assert.deepEqual(
    await page.locator('[data-item]').evaluateAll((rows) => rows.map((node) => node.dataset.item)),
    [...initial.map((item) => item.id), input.item.id, id, recovered.items[0].id],
  );
  await label.evaluate((node) => {
    window.savedContext = node;
  });
  await page.evaluate(() => window.fixture.sendText('reuse workspace'));
  await page.getByText('Workspace retained.', { exact: true }).waitFor();
  assert.equal(events().filter(({ type }) => type.startsWith('context.')).length, 1);
  assert.equal(await label.count(), 1);
  assert.equal(await label.evaluate((node) => node === window.savedContext), true);
  assert.equal(requests.filter(({ call }) => call.method === 'session/itemDetail').length, 0);
  assert.equal(
    frames.some(({ frame }) => JSON.stringify(frame).includes('WORKSPACE_MODEL_ONLY')),
    false,
  );
  console.error('Chromium: private baseline, changed Context, reconnect, and unchanged observation passed');
}
