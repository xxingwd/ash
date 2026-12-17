import assert from 'node:assert/strict';
import { launchBrowser } from './browser.js';

const { browser, page, serve } = await launchBrowser('src/main.tsx');
try {
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  await serve();
  await page.addInitScript(() => {
    const time = new Date('2026-01-01T00:00:00.000Z').valueOf();
    const date = (n) => new Date(time + n).toISOString();
    const row = (n) => ({
      id: 's' + n,
      root_id: 's' + n,
      project_id: 'p',
      parent_id: null,
      selected_branch_id: 'b' + n,
      title: 'Session ' + n,
      name: 's' + n,
      model: 'fixture/test',
      archived: false,
      created_at: date(n),
      updated_at: date(n),
      usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
      queued: 0,
      child_count: 0,
      current_step: null,
      status: 'idle',
      active_started_at: null,
      last_result: null,
    });
    const sessions = Array.from({ length: 10000 }, (_, i) => row(i));
    const project = { id: 'p', name: 'Project', directory: '/fixture', archived: false };
    window.WebSocket = class {
      static OPEN = 1;
      readyState = 1;
      constructor() {
        queueMicrotask(() => this.onopen());
        let seq = 0;
        window.updateCatalog = (patch) => {
          const data = JSON.stringify({
            jsonrpc: '2.0',
            method: 'watch.events',
            params: {
              watch_id: 'c',
              seq: String(++seq),
              events: [
                { type: 'sessions.updated', removed: [], sessions: [{ ...sessions.at(-1), ...patch }] },
              ],
            },
          });
          const start = performance.now();
          this.onmessage({ data });
          return performance.now() - start;
        };
      }
      close() {
        this.readyState = 3;
      }
      send(data) {
        const { id, method, params } = JSON.parse(data);
        let result;
        if (method === 'initialize') result = { instance_id: 'benchmark', protocol_version: 24 };
        else if (method === 'model/list') result = { current: 'fixture/test', choices: [] };
        else if (method === 'watch/open' && params.kind === 'catalog')
          result = { watch_id: 'c', seq: '0', projects: [project], sessions, bots: [] };
        else throw new Error('Unexpected ' + method);
        queueMicrotask(() => this.onmessage({ data: JSON.stringify({ jsonrpc: '2.0', id, result }) }));
      }
    };
  });
  await page.goto('https://flat.test/');
  const top = page.locator('.recent-sessions button').first();
  await top.waitFor({ timeout: 20000 });
  assert.match(await top.innerText(), /Session 9999/);
  const result = await page.evaluate(() => {
    const stats = {};
    const node = document.querySelector('.recent-sessions button');
    node.focus();
    for (const kind of ['usage', 'title', 'activity']) {
      const samples = [];
      for (let i = 1; i <= 110; i++) {
        const patch =
          kind === 'usage'
            ? { usage: { input_tokens: i, output_tokens: 0, generation_ms: 0 } }
            : kind === 'title'
              ? { title: 'Title ' + i }
              : {
                  updated_at: new Date(Date.UTC(2026, 1, 1) + i).toISOString(),
                  status: i % 2 ? 'running' : 'idle',
                };
        const elapsed = window.updateCatalog(patch);
        if (i > 10) samples.push(elapsed);
      }
      samples.sort((a, b) => a - b);
      stats[kind] = { median: samples[49], p95: samples[94], total: samples.reduce((a, b) => a + b, 0) };
      if (kind === 'title' && !node.textContent.includes('Title 110')) throw new Error('stale title');
    }
    if (!node.isConnected || document.activeElement !== node) throw new Error('lost focus');
    return stats;
  });
  const focused = await top.elementHandle();
  for (const [time, index] of [
    [9994, 5],
    [10001, 0],
  ]) {
    await page.evaluate(
      (offset) =>
        window.updateCatalog({
          updated_at: new Date(Date.UTC(2026, 0, 1) + offset).toISOString(),
        }),
      time,
    );
    assert.equal(await focused.evaluate((node) => node === document.activeElement), true);
    assert.equal(
      await page
        .locator('.recent-sessions button[data-session]')
        .nth(index)
        .evaluate((node, original) => node === original, focused),
      true,
    );
  }
  await page.evaluate(() => window.updateCatalog({ title: 'Last edited session' }));
  await page.locator('#show-commands').click();
  const search = page.locator('#command-palette input');
  const options = page.locator('#command-results [role=option]');
  await options.first().waitFor();
  assert.ok((await options.count()) < 40);
  await search.fill('Session');
  await options.first().getByText('Session 0', { exact: true }).waitFor();
  assert.ok((await options.count()) < 40);
  await search.press('ArrowUp');
  await page.waitForFunction(() => {
    const input = document.querySelector('#command-search');
    const active = document.getElementById(input.getAttribute('aria-activedescendant'));
    const list = document.querySelector('#command-results').getBoundingClientRect();
    const box = active?.getBoundingClientRect();
    return (
      active?.textContent.includes('Last edited session') &&
      box.top >= list.top &&
      box.bottom <= list.bottom + 1
    );
  });
  await search.fill('Last edited session');
  await page.locator('#command-palette').getByText('Last edited session', { exact: true }).waitFor();
  await page.keyboard.press('Escape');
  assert.deepEqual(errors, []);
  console.log(JSON.stringify(result));
} finally {
  await browser.close();
}
