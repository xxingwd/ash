import assert from 'node:assert/strict';

const summaryText = 'Compacted handoff: retain constraint Z. DETAIL_ONLY';

export async function summaryJourney({ page, requests, frames, resultFor, disconnect, finish }) {
  const snapshot = resultFor(1, 'watch/open', 'session');
  const { id, selected_branch_id } = snapshot.state.session;
  const scope = { session_id: id, branch_id: selected_branch_id };
  const events = () => frames.flatMap(({ frame }) => frame.params?.events ?? []);
  const detailReads = () => requests.filter(({ call }) => call.method === 'session/itemDetail');
  await page.evaluate(() => window.fixture.sendText('seed'));
  const oldReply = page.getByText(/^OLD_PREFIX_ANCHOR/);
  await oldReply.waitFor();
  await page.waitForFunction(() => window.fixture.idle());
  const original = events().find(({ type }) => type === 'message.ended').item;
  const revision =
    events().findLast(({ type }) => type === 'session.updated')?.revision ?? snapshot.state.revision;
  await oldReply.evaluate((node) => {
    window.savedOldReply = node;
  });
  const compact = page.evaluate(() => window.fixture.compact());
  // Keep relaying live frames before awaiting the RPC's terminal reply.
  void compact.catch(() => {});
  const running = page.getByRole('button', { name: '正在压缩上下文…' });
  await running.waitFor();
  assert.equal(await running.isEnabled(), false);
  const started = events().find(({ type }) => type === 'summary.started').item;
  assert.equal(started.phase, 'running');
  assert.deepEqual(requests.find(({ call }) => call.method === 'session/compact').call.params, {
    session_id: id,
    expected_revision: revision,
  });
  const row = page.locator(`[data-item="${started.id}"]`);
  assert.equal(detailReads().length, 0);
  finish();
  assert.equal(await compact, null);
  const process = page.locator(`[data-process-group="${started.id}"]`).getByRole('button').first();
  assert.equal(await process.getAttribute('aria-expanded'), 'false');
  await process.click();
  const heading = row.getByRole('button', { name: '上下文摘要' });
  await heading.waitFor();
  assert.equal(await heading.getAttribute('aria-expanded'), 'false');
  const ended = events().find(({ type }) => type === 'summary.ended').item;
  assert.deepEqual(ended, { ...started, phase: 'finished', preview: 'Context compacted' });
  assert.equal(await oldReply.evaluate((node) => node === window.savedOldReply), true);
  const fixed = await page.evaluate((cut) => window.fixture.readHistory(cut), ended.position);
  assert.deepEqual(fixed.items.slice(1), [original, ended]);
  assert.equal(
    frames.some(({ frame }) => JSON.stringify(frame).includes('DETAIL_ONLY')),
    false,
  );
  await heading.focus();
  await heading.evaluate((node) => {
    window.savedSummaryTrigger = node;
  });
  await row.evaluate((node) => {
    window.savedSummary = node;
  });
  await disconnect(1);
  await page.evaluate(() => window.fixture.connect());
  assert.equal(resultFor(1, 'initialize').instance_id, resultFor(2, 'initialize').instance_id);
  assert.equal(
    await heading.evaluate((node) => node === window.savedSummaryTrigger && node === document.activeElement),
    true,
  );
  assert.equal(await heading.getAttribute('aria-expanded'), 'false');
  assert.equal(detailReads().length, 0);
  await page.keyboard.press('Enter');
  await row.getByText(summaryText, { exact: true }).waitFor();
  assert.deepEqual(
    detailReads().map(({ call }) => call.params),
    [{ ...scope, item_id: started.id }],
  );
  assert.deepEqual(resultFor(2, 'session/itemDetail'), {
    kind: 'summary',
    item_id: started.id,
    result: { text: summaryText, covered: { ...scope, through: original.position } },
  });
  await page.evaluate(() => window.fixture.sendText('continue'));
  await page.getByText('constraint Z remains', { exact: true }).waitFor();
  assert.equal(await oldReply.evaluate((node) => node === window.savedOldReply), true);
  assert.equal(await row.evaluate((node) => node === window.savedSummary), true);
  assert.equal(detailReads().length, 1);
  console.error('Chromium: real manual compaction, preserved history, and single Summary detail read passed');
}
