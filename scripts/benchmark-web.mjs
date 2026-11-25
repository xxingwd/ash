#!/usr/bin/env node
// Production-client benchmark. No live backend or application source changes.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { cp, mkdir, readFile, readdir, realpath, stat, symlink, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { cpus, platform, release } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const options = { runs: 7, updates: 100, cpu: 4, interval: 16, out: `/tmp/ash-web-benchmark-${Date.now()}` };
for (let i = 2; i < process.argv.length; i += 2) {
  const key = process.argv[i].slice(2);
  if (!(key in options) || !process.argv[i + 1])
    throw new Error(`Unknown/incomplete option: ${process.argv[i]}`);
  options[key] = key === 'out' ? resolve(process.argv[i + 1]) : Number(process.argv[i + 1]);
}
for (const key of ['runs', 'updates', 'cpu', 'interval'])
  assert.ok(Number.isInteger(options[key]) && options[key] > 0);
const require = createRequire(join(root, 'web/package.json'));
const { chromium } = require('playwright');
const protocolVersion = 16;
const client = { name: 'solid', dir: 'web' };
const scenarios = ['history-open', 'stream-prose', 'stream-markdown', 'session-status', 'stream-burst'];
await mkdir(options.out, { recursive: true });
const snapshot = join(options.out, 'snapshot');
await mkdir(snapshot, { recursive: true });

async function command(cmd, args, cwd) {
  return new Promise((resolveCommand, reject) => {
    const child = spawn(cmd, args, { cwd, env: process.env });
    let output = '';
    child.stdout.on('data', (data) => {
      output += data;
    });
    child.stderr.on('data', (data) => {
      output += data;
    });
    child.on('error', reject);
    child.on('exit', (code) =>
      code === 0
        ? resolveCommand(output)
        : reject(new Error(`${cmd} ${args.join(' ')} exited ${code}\n${output}`)),
    );
  });
}
async function files(directory) {
  const found = [];
  for (const item of await readdir(directory, { withFileTypes: true })) {
    const path = join(directory, item.name);
    if (item.isDirectory()) found.push(...(await files(path)));
    else if (item.isFile()) found.push(path);
  }
  return found.sort();
}
const source = join(root, client.dir);
const sourceSnapshot = join(snapshot, client.dir);
await cp(source, sourceSnapshot, {
  recursive: true,
  filter: (path) =>
    !['node_modules', 'dist', 'tmp', '.vite'].includes(path.slice(source.length + 1).split('/')[0]),
});
const hash = createHash('sha256');
for (const path of await files(sourceSnapshot))
  hash.update(path.slice(sourceSnapshot.length)).update(await readFile(path));
const sourceHashes = { [client.dir]: hash.digest('hex') };
await symlink(await realpath(join(source, 'node_modules')), join(sourceSnapshot, 'node_modules'), 'dir');
const environment = {
  date: new Date().toISOString(),
  node: process.version,
  os: `${platform()} ${release()}`,
  cpuModel: cpus()[0].model,
  logicalCpus: cpus().length,
  options,
  gitHead: (await command('git', ['rev-parse', 'HEAD'], root)).trim(),
  gitStatus: await command('git', ['status', '--short'], root),
  sourceHashes,
  protocolVersion,
  versions: { solid: require('solid-js/package.json').version },
  harnessSha256: createHash('sha256')
    .update(await readFile(fileURLToPath(import.meta.url)))
    .digest('hex'),
};
await writeFile(join(options.out, 'environment.json'), JSON.stringify(environment, null, 2));
const build = join(options.out, client.name);
console.log(`Building ${client.name} from isolated source snapshot...`);
const started = performance.now();
const log = await command('npm', ['run', 'build', '--', '--outDir', build], sourceSnapshot);
const buildMs = performance.now() - started;
await writeFile(join(options.out, `${client.name}-build.log`), log);
const assets = [];
for (const path of await files(build)) {
  if (!['.js', '.css'].includes(extname(path))) continue;
  const data = await readFile(path);
  assets.push({ file: path.slice(build.length + 1), bytes: data.length, gzip: gzipSync(data).length });
}

const contentTypes = {
  '.html': 'text/html',
  '.js': 'text/javascript',
  '.css': 'text/css',
  '.json': 'application/json',
  '.svg': 'image/svg+xml',
  '.woff2': 'font/woff2',
  '.png': 'image/png',
  '.wasm': 'application/wasm',
};
async function serve(directory) {
  const cache = new Map();
  const server = createServer(async (req, res) => {
    try {
      let pathname = decodeURIComponent(new URL(req.url, 'http://localhost').pathname);
      let path = resolve(directory, `.${pathname}`);
      if (!path.startsWith(`${directory}/`)) path = join(directory, 'index.html');
      if (!extname(pathname) || !(await stat(path).catch(() => null))?.isFile())
        path = join(directory, 'index.html');
      if (!cache.has(path)) {
        const body = await readFile(path);
        const compressed = ['.html', '.js', '.css', '.json', '.svg'].includes(extname(path));
        cache.set(path, { body: compressed ? gzipSync(body) : body, compressed });
      }
      const item = cache.get(path);
      res.writeHead(200, {
        'Content-Type': contentTypes[extname(path)] || 'application/octet-stream',
        'Cache-Control': 'no-store',
        ...(item.compressed ? { 'Content-Encoding': 'gzip' } : {}),
      });
      res.end(item.body);
    } catch (error) {
      res.writeHead(500);
      res.end(String(error));
    }
  });
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  return { server, url: `http://127.0.0.1:${server.address().port}` };
}
const usage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
const date = '2026-11-12T00:00:00Z';
const fixtureId = (index) => `00000000-0000-4000-8000-${index.toString(16).padStart(12, '0')}`;
const project = {
  id: fixtureId(1),
  name: 'Benchmark',
  directory: '/tmp/ash-benchmark-fixture',
  archived: false,
};
const sessionId = fixtureId(1000);
const branchId = fixtureId(2000);
const activeTurnId = fixtureId(3019);
const activeItemId = fixtureId(4019);
const instanceId = fixtureId(2);
const protocolRanges = {
  history: fixtureId(3),
  queue: fixtureId(4),
  timeline: fixtureId(5),
};
const itemSelector = `[data-item="${activeItemId}"]`;
const rowSelector = `.session-row[data-session="${sessionId}"] .session-title`;
const inputName = '向 Ash 发送消息';
const baseSession = {
  id: sessionId,
  project_id: project.id,
  workspace_id: project.id,
  parent_id: null,
  root_id: sessionId,
  selected_branch_id: branchId,
  name: 'benchmark',
  title: 'Benchmark conversation',
  model: 'fixture',
  profile: null,
  archived: false,
  revision: '1',
  origin: null,
  created_at: date,
  updated_at: date,
  active_turn_id: activeTurnId,
  active_started_at: date,
  last_result: null,
  queued: 0,
  dispatch_enabled: true,
  bot_enabled: null,
  stopping: false,
  usage,
  current_step: null,
};
function messageBody(text) {
  return {
    kind: 'message',
    source: { kind: 'assistant' },
    content: [{ kind: 'text', text, truncated: false }],
    submission: null,
    reply_to: null,
  };
}
function messagePreview(text, limit = 16 * 1024) {
  const bytes = Buffer.from(text);
  let end = Math.min(bytes.length, limit);
  while ((bytes[end] & 0xc0) === 0x80) end--;
  const truncated = end < bytes.length;
  return {
    ...messageBody(text),
    content: [{ kind: 'text', text: bytes.toString('utf8', 0, end), truncated }],
    has_detail: truncated,
  };
}
const endOfTurn = (turn_id) => ({ kind: 'end_of_turn', turn_id });
function seed(scenario) {
  const prose = Array.from(
    { length: 160 },
    (_, i) =>
      `Stable paragraph ${i}. ${'This is a representative streamed response with stable historical content. '.repeat(3)}`,
  ).join('\n\n');
  const markdown = Array.from(
    { length: 55 },
    (_, i) =>
      `## Section ${i}\n\nA **formatted** paragraph with [a link](https://example.com), 中文文本 👋 and \`inline code\`. Here is some stable text to keep each section above the preview workload budget.\n\n- first item\n- second item\n\n\`\`\`typescript\nconst value${i} = { index: ${i}, ok: true };\n\`\`\`\n\n| Key | Value |\n| --- | --- |\n| index | ${i} |`,
  ).join('\n\n');
  const text =
    scenario === 'stream-markdown'
      ? `${markdown}\n\nStreaming tail.`
      : scenario === 'history-open'
        ? 'Initial active reply.'
        : prose;
  const turns = Array.from({ length: 20 }, (_, i) => ({
    id: fixtureId(3000 + i),
    session_id: sessionId,
    branch_id: branchId,
    created_at: date,
    state: {
      execution: 'conversation',
      parent: i ? endOfTurn(fixtureId(2999 + i)) : null,
      started_at: date,
      usage,
      consumed_through: null,
      ...(i === 19
        ? { kind: 'running' }
        : { kind: 'finished', finished_at: date, result: { kind: 'yielded' } }),
    },
    has_output: true,
    stats: { tool_calls: 0, edited_files: 0, coverage: 'complete' },
  }));
  const items = turns.map((turn, i) => ({
    id: fixtureId(4000 + i),
    turn_id: turn.id,
    position: 0,
    durability: i === 19 ? 'temporary' : 'confirmed',
    body: messagePreview(i === 19 ? text : `History turn ${i}. A short, stable completed reply.`),
  }));
  const activeItem = items.at(-1);
  // The history snapshot divides its 256 KiB budget across loaded Items. The
  // active timeline page has only one Item and gets the full per-Item budget.
  const historyItems = [
    ...items.slice(0, -1),
    { ...activeItem, body: messagePreview(text, Math.floor((256 * 1024) / items.length)) },
  ];
  const { has_detail: needsDetail } = activeItem.body;
  const detail = { ...activeItem, body: messageBody(text) };
  const sessions = Array.from({ length: scenario === 'session-status' ? 200 : 6 }, (_, i) => ({
    ...baseSession,
    id: fixtureId(1000 + i),
    root_id: fixtureId(1000 + i),
    selected_branch_id: fixtureId(2000 + i),
    title: i ? `Other session ${i}` : baseSession.title,
    active_turn_id: i ? null : activeTurnId,
    active_started_at: i ? null : date,
  }));
  const history = {
    range_id: protocolRanges.history,
    branch_id: branchId,
    visible_cursor: null, // The running Turn's only Item is still temporary.
    visible_ends: turns.map((turn) => (turn.id === activeTurnId ? null : endOfTurn(turn.id))),
    copy_items: Object.fromEntries(items.slice(0, -1).map((item) => [item.turn_id, item.id])),
    messages_complete: false, // The running Turn has not published all its Items in history.
    turn_ids: turns.map((turn) => turn.id),
    before: null,
    after: null,
  };
  const branches = [
    { id: branchId, session_id: sessionId, fork: null, head: { kind: 'running', turn_id: activeTurnId } },
  ];
  const timeline = {
    range: {
      range_id: protocolRanges.timeline,
      session_id: sessionId,
      turn_id: activeTurnId,
      start: 0,
      end: 1,
      before: null,
      after: null,
    },
    rows: [{ kind: 'item', item: activeItem }],
  };
  const expected =
    scenario === 'stream-markdown'
      ? 'Streaming tail.'
      : scenario === 'history-open'
        ? text
        : 'Stable paragraph 159.';
  return {
    text,
    turns,
    historyItems,
    activeItem,
    detail,
    needsDetail,
    sessions,
    history,
    branches,
    timeline,
    expected,
  };
}
function eventPackets(scenario, data, subscriptionId) {
  const packet = (event) =>
    JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: subscriptionId, event } });
  // The host emits an Item overview upsert, then a detail append for observers with that lease.
  // Every streaming workload already exceeds the overview budget, so this upsert stays unchanged.
  const overviewPacket = packet({
    kind: 'item_update',
    update: { session_id: sessionId, turn_id: activeTurnId, item: data.activeItem },
  });
  let offset = data.text.length;
  return Array.from({ length: options.updates }, (_, i) => {
    const marker = `BENCH_${String(i).padStart(5, '0')}`;
    if (scenario === 'session-status') {
      return {
        expected: marker,
        packets: [
          packet({
            kind: 'session',
            view: {
              ...baseSession,
              revision: String(i + 2),
              title: marker,
              usage: { ...usage, output_tokens: i + 1 },
            },
          }),
        ],
      };
    }
    const text = ` Stream token ${marker}.`;
    const detailPacket = packet({
      kind: 'item_detail_update',
      session_id: sessionId,
      turn_id: activeTurnId,
      item_id: activeItemId,
      operation: { kind: 'text_append', content_index: 0, utf16_offset: offset, text },
    });
    offset += text.length; // JavaScript string length is in UTF-16 code units, not UTF-8 bytes.
    return { expected: text, packets: [overviewPacket, detailPacket] };
  });
}
const metricValues = (result) => Object.fromEntries(result.metrics.map(({ name, value }) => [name, value]));
async function sample(browser, client, scenario) {
  const data = seed(scenario);
  const context = await browser.newContext({
    viewport: { width: 1440, height: 960 },
    colorScheme: 'light',
    reducedMotion: 'reduce',
    serviceWorkers: 'block',
  });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send('Performance.enable');
  await cdp.send('Network.enable');
  await cdp.send('Network.setCacheDisabled', { cacheDisabled: true });
  await cdp.send('Emulation.setCPUThrottlingRate', { rate: options.cpu });
  const errors = [],
    consoleErrors = [],
    unexpected = [],
    calls = [];
  page.on('pageerror', (error) => errors.push(error.stack || error.message));
  page.on('console', (message) => {
    if (message.type() === 'error') consoleErrors.push(message.text());
  });
  await page.route('**/*', (route) => {
    const url = new URL(route.request().url());
    if (url.origin === client.url && url.pathname !== '/rpc' && !url.pathname.startsWith('/api/'))
      return route.continue();
    unexpected.push(route.request().url());
    return route.abort();
  });
  await page.addInitScript(
    ({
      selector,
      data,
      project,
      protocolVersion,
      protocolRanges,
      sessionId,
      activeTurnId,
      activeItemId,
      instanceId,
    }) => {
      const ready = new MutationObserver(() => {
        if (
          document.querySelector(selector)?.textContent.includes(data.expected) &&
          document.querySelector('textarea')
        ) {
          ready.disconnect();
          requestAnimationFrame(() =>
            requestAnimationFrame(() => {
              window.__benchReadyMs = performance.now();
            }),
          );
        }
      });
      ready.observe(document, { subtree: true, childList: true, characterData: true });
      window.__benchCalls = [];
      window.__benchUnexpected = [];
      const subscriptions = new Map();
      let serial = 0;
      let rangeSerial = 0;
      const detailRanges = new Map();
      window.__benchSubscriptions = subscriptions;
      // Mock only the socket boundary. The app's real JSON parser, projection and UI still run.
      window.WebSocket = class extends EventTarget {
        static CONNECTING = 0;
        static OPEN = 1;
        static CLOSING = 2;
        static CLOSED = 3;
        readyState = 0;
        text = data.text;
        constructor(url) {
          super();
          this.url = String(url);
          if (this.url !== `${location.origin.replace(/^http/, 'ws')}/rpc`) {
            window.__benchUnexpected.push(this.url);
            throw new Error(`Unexpected WebSocket: ${this.url}`);
          }
          subscriptions.clear();
          detailRanges.clear();
          window.__benchSocket = this;
          queueMicrotask(() => {
            this.readyState = 1;
            this.dispatchEvent(new Event('open'));
          });
        }
        dispatchEvent(event) {
          const result = super.dispatchEvent(event);
          this[`on${event.type}`]?.call(this, event);
          return result;
        }
        close() {
          if (this.readyState !== 3) {
            this.readyState = 3;
            this.dispatchEvent(new Event('close'));
          }
        }
        receive(packet) {
          this.dispatchEvent(new MessageEvent('message', { data: JSON.stringify(packet) }));
        }
        publish(update) {
          if (update.packets.length === 2) this.text += update.expected;
          const packets = detailRanges.size ? update.packets : update.packets.slice(0, 1);
          for (const data of packets) this.dispatchEvent(new MessageEvent('message', { data }));
        }
        send(raw) {
          const req = JSON.parse(raw);
          window.__benchCalls.push(req.method);
          queueMicrotask(() => {
            const params = req.params;
            const scope = params.scope;
            const observed = subscriptions.get(params.subscription_id);
            const respond = (result) => this.receive({ jsonrpc: '2.0', id: req.id, result });
            if (req.method === 'initialize' && params.protocol_version === protocolVersion) {
              respond({ instance_id: instanceId, protocol_version: protocolVersion });
              return;
            }
            if (req.method === 'model/list') {
              respond({
                current: 'fixture',
                choices: [
                  { id: 'fixture', name: 'Fixture', provider: 'fixture', current: true, recent: true },
                ],
              });
              return;
            }
            if (req.method === 'subscription/subscribe') {
              const selected = scope.kind === 'session' && scope.session_id === sessionId;
              const inProject = scope.kind === 'project' && scope.project_id === project.id;
              if (selected || inProject || scope.kind === 'projects') {
                const subscription_id = String(++serial);
                subscriptions.set(subscription_id, scope);
                respond({ subscription_id });
                this.receive({
                  jsonrpc: '2.0',
                  method: 'snapshot',
                  params: {
                    subscription_id,
                    snapshot: {
                      scope,
                      projects: [project],
                      sessions: selected ? data.sessions.slice(0, 1) : inProject ? data.sessions : [],
                      turns: selected ? data.turns : [],
                      items: selected ? data.historyItems : [],
                      branches: selected ? data.branches : [],
                      history: selected ? data.history : null,
                      queue_next: null,
                      queue_range_id: selected ? protocolRanges.queue : null,
                    },
                  },
                });
                return;
              }
            }
            if (observed?.kind === 'session' && params.session_id === sessionId && params.request_id) {
              let page;
              if (
                req.method === 'session/timeline' &&
                params.turn_id === activeTurnId &&
                params.position?.kind === 'latest'
              )
                page = { kind: 'timeline', page: data.timeline };
              else if (
                req.method === 'session/itemDetail' &&
                params.item_id === activeItemId &&
                data.needsDetail
              ) {
                const range_id = `00000000-0000-4000-8000-${(++rangeSerial + 6000).toString(16).padStart(12, '0')}`;
                detailRanges.set(range_id, params.subscription_id);
                const detail = {
                  ...data.detail,
                  body: {
                    ...data.detail.body,
                    content: [{ kind: 'text', text: this.text, truncated: false }],
                  },
                };
                page = { kind: 'item_detail', range_id, detail };
              }
              if (page) {
                respond(null);
                this.receive({
                  jsonrpc: '2.0',
                  method: 'page',
                  params: { subscription_id: params.subscription_id, request_id: params.request_id, page },
                });
                return;
              }
            }
            if (observed && req.method === 'subscription/unsubscribe') {
              subscriptions.delete(params.subscription_id);
              for (const [range, subscription] of detailRanges)
                if (subscription === params.subscription_id) detailRanges.delete(range);
              respond(null);
              return;
            }
            if (observed && ['subscription/cancelRead', 'subscription/releaseRange'].includes(req.method)) {
              if (detailRanges.get(params.range_id) === params.subscription_id)
                detailRanges.delete(params.range_id);
              respond(null);
              return;
            }
            window.__benchUnexpected.push({ method: req.method, params });
            this.receive({
              jsonrpc: '2.0',
              id: req.id,
              error: { code: -32601, message: `Unexpected benchmark RPC: ${req.method}` },
            });
          });
        }
      };
      window.__benchLongTasks = [];
      new PerformanceObserver((list) =>
        window.__benchLongTasks.push(
          ...list.getEntries().map((e) => ({ start: e.startTime, duration: e.duration })),
        ),
      ).observe({ type: 'longtask', buffered: true });
      localStorage.setItem('ash.last-session', JSON.stringify({ project: 'p1', id: 's1' }));
    },
    {
      selector: itemSelector,
      data,
      project,
      protocolVersion,
      protocolRanges,
      sessionId,
      activeTurnId,
      activeItemId,
      instanceId,
    },
  );
  try {
    const startupBefore = metricValues(await cdp.send('Performance.getMetrics'));
    await page.goto(`${client.url}/sessions/${sessionId}`, { waitUntil: 'load' });
    const input = page.getByRole('textbox', { name: inputName, exact: true });
    await page.locator(`${itemSelector} p`).first().waitFor({ timeout: 15000 });
    await input.waitFor();
    await page.waitForFunction(() => window.__benchReadyMs > 0, null, { timeout: 15000 });
    const initial = await page.evaluate(
      async ({ selector, expected }) => {
        const node = document.querySelector(selector);
        if (!node.textContent.includes(expected)) throw new Error('Initial response text did not render');
        await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
        return {
          readyMs: window.__benchReadyMs,
          domNodes: document.getElementsByTagName('*').length,
          loadedTurns: document.querySelectorAll('.conversation-list [data-turn-key]').length,
          renderedTurns: document.querySelectorAll('.conversation-list [data-turn]').length,
          resources: performance.getEntriesByType('resource').map((e) => ({
            name: new URL(e.name).pathname,
            type: e.initiatorType,
            bytes: e.encodedBodySize,
          })),
        };
      },
      { selector: itemSelector, expected: data.expected },
    );
    const startupAfter = metricValues(await cdp.send('Performance.getMetrics'));
    // Finish lazy highlighting/fonts/scroll effects before measuring steady-state updates.
    await page.waitForLoadState('networkidle');
    await page.evaluate(() => document.fonts.ready);
    initial.settled = await page.evaluate(
      ({ selector }) => ({
        resources: performance
          .getEntriesByType('resource')
          .map((e) => ({ name: new URL(e.name).pathname, type: e.initiatorType, bytes: e.encodedBodySize })),
        messageWidth: document.querySelector(`${selector} p`).getBoundingClientRect().width,
      }),
      { selector: itemSelector },
    );
    await input.fill('benchmark draft must survive');
    await input.focus();
    await page.evaluate(
      () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))),
    );
    const targetScope = scenario === 'session-status' ? 'project' : 'session';
    const subscriptionId = await page.evaluate(
      (kind) => [...window.__benchSubscriptions].find(([, scope]) => scope.kind === kind)?.[0],
      targetScope,
    );
    assert.ok(subscriptionId, `Missing ${targetScope} observation`);
    assert.ok(scenario === 'history-open' || scenario === 'session-status' || data.needsDetail);
    const updates = scenario === 'history-open' ? [] : eventPackets(scenario, data, subscriptionId);
    const expectedTail =
      scenario === 'session-status'
        ? updates.at(-1).expected
        : updates.map((update) => update.expected).join('');
    const before = metricValues(await cdp.send('Performance.getMetrics'));
    const measured = await page.evaluate(
      async ({ selector, row, scenario, updates, expectedTail, interval }) => {
        const targetSelector = scenario === 'session-status' ? row : selector;
        const target = document.querySelector(targetSelector);
        if (!target) throw new Error('Benchmark target not found');
        const prefix = document.querySelector(`${selector} p`);
        const initialReply = document.querySelector(selector).textContent;
        const input = document.activeElement;
        const latencies = [],
          serviceLatencies = [],
          deliveryLateness = [],
          frames = [],
          deliveries = [],
          pending = [];
        let added = 0,
          removed = 0,
          texts = 0,
          lastFrame = 0,
          frameId,
          commits = 0,
          finish;
        const finished = new Promise((done) => {
          finish = done;
        });
        const observer = new MutationObserver((records) => {
          for (const record of records) {
            added += record.addedNodes.length;
            removed += record.removedNodes.length;
            if (record.type === 'characterData') texts++;
          }
          if (!pending.length) return;
          const current = target.isConnected ? target : document.querySelector(targetSelector);
          const last = current?.textContent
            .slice(-300)
            .match(/BENCH_\d+/g)
            ?.at(-1);
          if (!last) return;
          const seen = Number(last.slice(6)),
            now = performance.now();
          let consumed = 0;
          while (pending[0]?.index <= seen) {
            const item = pending.shift();
            latencies.push(now - item.due);
            serviceLatencies.push(now - item.started);
            consumed++;
          }
          if (consumed) commits++;
          if (seen === updates.length - 1) finish();
        });
        observer.observe(document.body, { subtree: true, childList: true, characterData: true });
        const frame = (time) => {
          if (lastFrame) frames.push(time - lastFrame);
          lastFrame = time;
          frameId = requestAnimationFrame(frame);
        };
        frameId = requestAnimationFrame(frame);
        await new Promise(requestAnimationFrame);
        const started = performance.now();
        const deliver = (index) => {
          const now = performance.now(),
            due = scenario === 'stream-burst' ? started : started + interval * (index + 1);
          deliveries.push(now);
          deliveryLateness.push(Math.max(0, now - due));
          pending.push({ index, started: now, due });
          window.__benchSocket.publish(updates[index]);
        };
        if (scenario === 'stream-burst') {
          // Deliberately one JS task, not a claim about native WebSocket task scheduling.
          for (let index = 0; index < updates.length; index++) deliver(index);
        } else if (updates.length) {
          // Independent deadlines preserve offered load even when the renderer falls behind.
          // Latency includes lateness against that deadline, avoiding coordinated omission.
          await new Promise((done) =>
            updates.forEach((_, index) => {
              setTimeout(
                () => {
                  deliver(index);
                  if (index === updates.length - 1) done();
                },
                Math.max(0, started + interval * (index + 1) - performance.now()),
              );
            }),
          );
        }
        if (updates.length) {
          let timeout;
          try {
            await Promise.race([
              finished,
              new Promise((_, reject) => {
                timeout = setTimeout(() => reject(new Error('Final DOM update timed out')), 10000);
              }),
            ]);
          } finally {
            clearTimeout(timeout);
          }
        }
        await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
        const ended = performance.now();
        await new Promise((done) => setTimeout(done, 0));
        observer.disconnect();
        cancelAnimationFrame(frameId);
        const finalItem = document.querySelector(selector);
        const finalTail = [...(finalItem?.querySelectorAll('p') ?? [])].at(-1)?.textContent.trimEnd();
        const finalTitle = scenario === 'session-status' ? document.querySelector(row)?.textContent : null;
        const expectedFinalState =
          expectedTail && scenario !== 'session-status'
            ? finalTail?.endsWith(expectedTail)
            : finalItem?.textContent === initialReply &&
              (scenario !== 'session-status' || finalTitle === expectedTail);
        return {
          expectedFinalState,
          ...(expectedFinalState ? {} : { finalTextSample: (finalTitle ?? finalTail)?.slice(-300) }),
          elapsedMs: ended - started,
          latencies,
          serviceLatencies,
          deliveryLateness,
          frames,
          deliveries,
          commits,
          added,
          removed,
          textMutations: texts,
          prefixRetained: prefix.isConnected && prefix === document.querySelector(`${selector} p`),
          draftRetained: input === document.activeElement && input.value === 'benchmark draft must survive',
          domNodes: document.getElementsByTagName('*').length,
          longTasks: window.__benchLongTasks.filter(
            (entry) => entry.start + entry.duration > started && entry.start < ended,
          ),
        };
      },
      {
        selector: itemSelector,
        row: rowSelector,
        scenario,
        updates,
        expectedTail,
        interval: options.interval,
      },
    );
    const after = metricValues(await cdp.send('Performance.getMetrics'));
    const issues = [];
    if (initial.loadedTurns !== data.turns.length) issues.push('Not all seeded Turns were loaded');
    if (measured.latencies.length !== updates.length || !measured.expectedFinalState)
      issues.push('Final cumulative text/latest revision was not observed');
    if (!measured.prefixRetained) issues.push('Stable paragraph was replaced');
    if (!measured.draftRetained) issues.push('Draft/focus was lost');
    const wire = await page.evaluate(() => ({
      calls: window.__benchCalls,
      unexpected: window.__benchUnexpected,
    }));
    calls.push(...wire.calls);
    unexpected.push(...wire.unexpected);
    issues.push(
      ...errors.map((e) => `Browser error: ${e}`),
      ...unexpected.map(
        (e) => `Unexpected RPC/network call: ${typeof e === 'string' ? e : JSON.stringify(e)}`,
      ),
    );
    const screenshot = issues.length ? `failure-${client.name}-${scenario}-${Date.now()}.png` : null;
    if (screenshot) await page.screenshot({ path: join(options.out, screenshot) });
    await cdp.send('HeapProfiler.collectGarbage');
    const retained = metricValues(await cdp.send('Performance.getMetrics'));
    const cpuDelta = (end, start) =>
      Object.fromEntries(
        ['TaskDuration', 'ScriptDuration', 'LayoutDuration', 'RecalcStyleDuration'].map((key) => [
          key,
          (end[key] - start[key]) * 1000,
        ]),
      );
    const result = {
      client: client.name,
      scenario,
      valid: issues.length === 0,
      issues,
      consoleErrors,
      screenshot,
      initial,
      measured,
      startupCpu: cpuDelta(startupAfter, startupBefore),
      cpu: scenario === 'history-open' ? cpuDelta(startupAfter, startupBefore) : cpuDelta(after, before),
      heapMiB: retained.JSHeapUsedSize / 1024 ** 2,
      calls,
      fixture: {
        turns: data.turns.length,
        items: data.historyItems.length,
        sessions: data.sessions.length,
        activeTextCharacters: data.text.length,
      },
    };
    return result;
  } catch (error) {
    const stamp = Date.now();
    const wire = await page
      .evaluate(() => ({
        calls: window.__benchCalls,
        unexpected: window.__benchUnexpected,
        socketReadyState: window.__benchSocket?.readyState,
      }))
      .catch(() => null);
    const diagnostic = {
      client: client.name,
      scenario,
      error: error.stack || error.message,
      errors,
      consoleErrors,
      unexpected,
      wire,
    };
    await writeFile(
      join(options.out, `failure-${client.name}-${scenario}-${stamp}.json`),
      JSON.stringify(diagnostic, null, 2),
    );
    await page.screenshot({
      path: join(options.out, `failure-${client.name}-${scenario}-${stamp}.png`),
    });
    throw new Error(
      `${client.name}/${scenario}: ${error.message}\npage errors=${JSON.stringify(errors)}\nunexpected=${JSON.stringify(unexpected)}\nwire=${JSON.stringify(wire)}`,
      { cause: error },
    );
  } finally {
    await context.close();
  }
}
const percentile = (values, p) => {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted.length ? sorted[Math.max(0, Math.ceil(sorted.length * p) - 1)] : null;
};
const median = (values) => {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b),
    i = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[i] : (sorted[i - 1] + sorted[i]) / 2;
};
const results = [],
  warmups = [];
async function attempt(browser, client, scenario) {
  try {
    return await sample(browser, client, scenario);
  } catch (error) {
    return { client: client.name, scenario, valid: false, issues: [error.message] };
  }
}
let browser;
try {
  Object.assign(client, await serve(build));
  browser = await chromium.launch({
    headless: true,
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  environment.browser = browser.version();
  for (const scenario of scenarios) {
    console.log(`Warm-up ${client.name}/${scenario}`);
    const warmup = await attempt(browser, client, scenario);
    warmups.push(warmup);
    await writeFile(join(options.out, 'warmups.json'), JSON.stringify(warmups, null, 2));
    if (!warmup.valid) console.error(`Warm-up failed: ${JSON.stringify(warmup.issues)}`);
    for (let run = 0; run < options.runs; run++) {
      const result = await attempt(browser, client, scenario);
      results.push({ run: run + 1, ...result });
      await writeFile(join(options.out, 'raw.json'), JSON.stringify(results, null, 2));
      console.log(
        `${scenario} ${client.name} #${run + 1}: ${result.valid ? 'PASS' : 'FAIL'} ready=${result.initial?.readyMs.toFixed(1) ?? '-'}ms task=${result.cpu?.TaskDuration.toFixed(1) ?? '-'}ms p95=${percentile(result.measured?.latencies ?? [], 0.95)?.toFixed(2) ?? '-'}ms${result.valid ? '' : ` ${JSON.stringify(result.issues)}`}`,
      );
    }
  }
  const summary = scenarios.map((scenario) => {
    const attempts = results.filter((r) => r.scenario === scenario);
    const rows = attempts.filter((r) => r.valid);
    return {
      scenario,
      client: client.name,
      runs: attempts.length,
      validRuns: rows.length,
      failedRuns: attempts.length - rows.length,
      warmupFailed: warmups.some((r) => r.scenario === scenario && !r.valid),
      readyMs: median(rows.map((r) => r.initial.readyMs)),
      loadedTurns: median(rows.map((r) => r.initial.loadedTurns)),
      renderedTurns: median(rows.map((r) => r.initial.renderedTurns)),
      taskMs: median(rows.map((r) => r.cpu.TaskDuration)),
      elapsedMs: scenario === 'history-open' ? null : median(rows.map((r) => r.measured.elapsedMs)),
      commits: median(rows.map((r) => r.measured.commits)),
      deliveryIntervalMedianMs: percentile(
        rows.flatMap((r) => r.measured.deliveries.slice(1).map((t, i) => t - r.measured.deliveries[i])),
        0.5,
      ),
      scriptMs: median(rows.map((r) => r.cpu.ScriptDuration)),
      layoutMs: median(rows.map((r) => r.cpu.LayoutDuration + r.cpu.RecalcStyleDuration)),
      updateMedianMs: percentile(
        rows.flatMap((r) => r.measured.latencies),
        0.5,
      ),
      updateP95Ms: percentile(
        rows.flatMap((r) => r.measured.latencies),
        0.95,
      ),
      serviceP95Ms: percentile(
        rows.flatMap((r) => r.measured.serviceLatencies),
        0.95,
      ),
      deliveryLatenessP95Ms: percentile(
        rows.flatMap((r) => r.measured.deliveryLateness),
        0.95,
      ),
      frameP95Ms: percentile(
        rows.flatMap((r) => r.measured.frames),
        0.95,
      ),
      framesOver25Ms: median(rows.map((r) => r.measured.frames.filter((ms) => ms > 25).length)),
      longTasks: median(rows.map((r) => r.measured.longTasks.length)),
      added: median(rows.map((r) => r.measured.added)),
      removed: median(rows.map((r) => r.measured.removed)),
      domNodes: median(rows.map((r) => r.measured.domNodes)),
      heapMiB: median(rows.map((r) => r.heapMiB)),
      initialJsGzip: median(
        rows.map((r) =>
          r.initial.settled.resources
            .filter((e) => e.name.endsWith('.js'))
            .reduce((sum, e) => sum + e.bytes, 0),
        ),
      ),
      prefixAndDraftRetained:
        rows.length > 0 && rows.every((r) => r.measured.prefixRetained && r.measured.draftRetained),
    };
  });
  await writeFile(
    join(options.out, 'summary.json'),
    JSON.stringify(
      {
        environment,
        builds: [{ name: client.name, buildMs, assets }],
        summary,
      },
      null,
      2,
    ),
  );
  console.table(summary);
  console.log(`Results: ${options.out}`);
  if ([...results, ...warmups].some((r) => !r.valid)) process.exitCode = 1;
} finally {
  await browser?.close();
  if (client.server) await new Promise((done) => client.server.close(done));
}
