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
const require = createRequire(join(root, 'web-new/package.json'));
const { chromium } = require('playwright');
const clients = [
  {
    name: 'solid',
    dir: 'web',
    message: '#message-m19',
    row: '.session-row[data-session="s1"]',
    inputName: '向 Ash 发送消息',
  },
  {
    name: 'react',
    dir: 'web-new',
    message: '[data-message-id="m19"]',
    row: '[data-session-id="s1"]',
    inputName: '消息',
  },
];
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
const sourceHashes = {};
for (const client of clients) {
  const from = join(root, client.dir),
    to = join(snapshot, client.dir);
  await cp(from, to, {
    recursive: true,
    filter: (path) =>
      !['node_modules', 'dist', 'tmp', '.vite'].includes(path.slice(from.length + 1).split('/')[0]),
  });
  const hash = createHash('sha256');
  for (const path of await files(to)) hash.update(path.slice(to.length)).update(await readFile(path));
  sourceHashes[client.dir] = hash.digest('hex');
  await symlink(await realpath(join(from, 'node_modules')), join(to, 'node_modules'), 'dir');
}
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
  versions: Object.fromEntries(
    clients.map((c) => [
      c.name,
      require(
        join(
          root,
          c.dir,
          'node_modules',
          c.name === 'solid' ? 'solid-js/package.json' : 'react/package.json',
        ),
      ).version,
    ]),
  ),
  reactCompilerEnabled: false,
  harnessSha256: createHash('sha256')
    .update(await readFile(fileURLToPath(import.meta.url)))
    .digest('hex'),
};
await writeFile(join(options.out, 'environment.json'), JSON.stringify(environment, null, 2));
for (const client of clients) {
  console.log(`Building ${client.name} from isolated source snapshot...`);
  const started = performance.now();
  const log = await command(
    'npm',
    ['run', 'build', '--', '--outDir', join(options.out, client.name)],
    join(snapshot, client.dir),
  );
  client.buildMs = performance.now() - started;
  await writeFile(join(options.out, `${client.name}-build.log`), log);
  client.assets = [];
  for (const path of await files(join(options.out, client.name))) {
    if (!['.js', '.css'].includes(extname(path))) continue;
    const data = await readFile(path);
    client.assets.push({
      file: path.slice(join(options.out, client.name).length + 1),
      bytes: data.length,
      gzip: gzipSync(data).length,
    });
  }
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
const project = { id: 'p1', name: 'Benchmark', directory: '/tmp/ash-benchmark-fixture', archived: false };
const baseSession = {
  id: 's1',
  project_id: 'p1',
  parent_id: null,
  root_id: 's1',
  selected_branch_id: 'b1',
  name: 'benchmark',
  title: 'Benchmark conversation',
  model: 'fixture',
  profile: null,
  archived: false,
  revision: '1',
  origin: null,
  created_at: date,
  updated_at: date,
  active_message_id: 'm19',
  active_started_at: date,
  last_result: null,
  queued: 0,
  dispatch_enabled: true,
  bot_enabled: null,
  stopping: false,
  usage,
  current_step: null,
};
function seed(scenario) {
  const prose = Array.from(
    { length: 160 },
    (_, i) =>
      `Stable paragraph ${i}. ${'This is a representative streamed response with stable historical content. '.repeat(3)}`,
  ).join('\n\n');
  const markdown = Array.from(
    { length: 55 },
    (_, i) =>
      `## Section ${i}\n\nA **formatted** paragraph with [a link](https://example.com), 中文文本 and \`inline code\`.\n\n- first item\n- second item\n\n\`\`\`typescript\nconst value${i} = { index: ${i}, ok: true };\n\`\`\`\n\n| Key | Value |\n| --- | --- |\n| index | ${i} |`,
  ).join('\n\n');
  const text =
    scenario === 'stream-markdown'
      ? `${markdown}\n\nStreaming tail.`
      : scenario === 'history-open'
        ? 'Initial active reply.'
        : prose;
  const messages = Array.from({ length: 20 }, (_, i) => ({
    id: `m${i}`,
    session_id: 's1',
    branch_id: 'b1',
    parent_id: i ? `m${i - 1}` : null,
    role: 'assistant',
    kind: 'normal',
    parts: [
      {
        id: `t${i}`,
        position: 0,
        durability: i === 19 ? 'temporary' : 'confirmed',
        body: {
          kind: 'text',
          text: i === 19 ? text : `History message ${i}. A short, stable completed reply.`,
        },
      },
    ],
    overview: {
      user_receipts: [],
      outside: [`t${i}`],
      process_count: 0,
      tool_count: 0,
      copy: null,
      has_output: true,
      phase: 'working',
    },
    queue_order: null,
    queue: null,
    execution:
      i === 19
        ? { kind: 'running', started_at: date, usage }
        : { kind: 'finished', started_at: date, finished_at: date, result: { kind: 'yielded' }, usage },
    reply_to: null,
    mode: null,
    origin: null,
    created_at: date,
  }));
  const sessions = Array.from({ length: scenario === 'session-status' ? 200 : 6 }, (_, i) => ({
    ...baseSession,
    id: `s${i + 1}`,
    root_id: `s${i + 1}`,
    selected_branch_id: `b${i + 1}`,
    title: i ? `Other session ${i}` : baseSession.title,
    active_message_id: i ? null : 'm19',
    active_started_at: i ? null : date,
  }));
  return { text, messages, sessions };
}
function eventPackets(scenario, data) {
  let offset = data.text.length;
  return Array.from({ length: options.updates }, (_, i) => {
    const marker = `BENCH_${String(i).padStart(5, '0')}`;
    const text = ` Stream token ${marker}.`;
    const event =
      scenario === 'session-status'
        ? {
            kind: 'session',
            view: {
              ...baseSession,
              revision: String(i + 2),
              title: marker,
              usage: { ...usage, output_tokens: i + 1 },
            },
          }
        : {
            kind: 'message_update',
            update: {
              session_id: 's1',
              message_id: 'm19',
              state: null,
              overview: null,
              parts: [],
              operations: [{ kind: 'append', part_id: 't19', offset, text }],
            },
          };
    offset += text.length;
    return {
      marker,
      packet: JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: {
          subscription_id: JSON.stringify({
            kind: scenario === 'session-status' ? 'project' : 'session',
            ...(scenario === 'session-status' ? { project_id: 'p1' } : { session_id: 's1' }),
          }),
          event,
        },
      }),
    };
  });
}
const metricValues = (result) => Object.fromEntries(result.metrics.map(({ name, value }) => [name, value]));
async function sample(browser, client, scenario) {
  const data = seed(scenario);
  const context = await browser.newContext({
    viewport: { width: 1440, height: 960 },
    colorScheme: 'light',
    reducedMotion: 'reduce',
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
    if (url.origin === client.url && !url.pathname.startsWith('/api/')) return route.continue();
    unexpected.push(route.request().url());
    return route.abort();
  });
  await page.addInitScript(
    ({ selector, expected, data, project, date }) => {
      const ready = new MutationObserver(() => {
        if (
          document.querySelector(selector)?.textContent.includes(expected) &&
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
      // Mock only the socket boundary. The app's real JSON parser, projection and UI still run.
      window.WebSocket = class extends EventTarget {
        static CONNECTING = 0;
        static OPEN = 1;
        static CLOSING = 2;
        static CLOSED = 3;
        readyState = 0;
        constructor(url) {
          super();
          this.url = String(url);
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
        send(raw) {
          const req = JSON.parse(raw);
          window.__benchCalls.push(req.method);
          queueMicrotask(() => {
            let result;
            if (req.method === 'initialize') result = { instance_id: 'benchmark', protocol_version: 11 };
            else if (req.method === 'model/list')
              result = {
                current: 'fixture',
                choices: [
                  { id: 'fixture', name: 'Fixture', provider: 'fixture', current: true, recent: true },
                ],
              };
            else if (req.method === 'subscription/subscribe')
              result = { subscription_id: JSON.stringify(req.params.scope) };
            else if (req.method === 'session/process') {
              const message = data.messages.find((m) => m.id === req.params.message_id);
              this.receive({
                jsonrpc: '2.0',
                method: 'page',
                params: {
                  subscription_id: req.params.subscription_id,
                  request_id: req.params.request_id,
                  page: {
                    kind: 'process',
                    range: {
                      range_id: `process-${message.id}`,
                      session_id: 's1',
                      message_id: message.id,
                      start: 0,
                      end: message.parts.length,
                      before: null,
                      after: null,
                    },
                    parts: message.parts,
                  },
                },
              });
              result = null;
            } else if (['subscription/unsubscribe', 'subscription/releaseRange'].includes(req.method))
              result = null;
            else {
              window.__benchUnexpected.push(req.method);
              this.receive({
                jsonrpc: '2.0',
                id: req.id,
                error: { code: -32601, message: `Unexpected benchmark RPC: ${req.method}` },
              });
              return;
            }
            this.receive({ jsonrpc: '2.0', id: req.id, result });
            if (req.method === 'subscription/subscribe') {
              const scope = req.params.scope,
                selected = scope.kind === 'session' && scope.session_id === 's1';
              this.receive({
                jsonrpc: '2.0',
                method: 'snapshot',
                params: {
                  subscription_id: result.subscription_id,
                  snapshot: {
                    scope,
                    projects: scope.kind === 'projects' ? [project] : [],
                    sessions: scope.kind === 'projects' ? [] : data.sessions,
                    messages: selected ? data.messages : [],
                    branches: selected
                      ? [{ id: 'b1', session_id: 's1', head_message_id: 'm19', fork_message_id: null }]
                      : [],
                    history: selected
                      ? {
                          range_id: 'benchmark-history',
                          start_depth: 0,
                          branch_id: 'b1',
                          path_head: 'm19',
                          message_ids: data.messages.map((m) => m.id),
                          before: null,
                          after: null,
                        }
                      : null,
                    queue_next: null,
                    queue_range_id: null,
                    communications: { entries: [], before: null },
                  },
                },
              });
            }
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
      selector: client.message,
      expected:
        scenario === 'stream-markdown'
          ? 'Section 54'
          : scenario === 'history-open'
            ? 'Initial active reply.'
            : 'Stable paragraph 159.',
      data,
      project,
      date,
    },
  );
  try {
    const startupBefore = metricValues(await cdp.send('Performance.getMetrics'));
    await page.goto(`${client.url}/sessions/s1`, { waitUntil: 'load' });
    await page.locator(`${client.message} p`).first().waitFor({ timeout: 45000 });
    await page.getByRole('textbox', { name: client.inputName, exact: true }).waitFor();
    await page.waitForFunction(() => window.__benchReadyMs > 0);
    const initial = await page.evaluate(
      async ({ selector, expected }) => {
        const node = document.querySelector(selector);
        if (!node.textContent.includes(expected)) throw new Error('Initial response text did not render');
        await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
        return {
          readyMs: window.__benchReadyMs,
          domNodes: document.getElementsByTagName('*').length,
          renderedMessages: document.querySelectorAll('[data-message-id], [data-message]').length,
          resources: performance.getEntriesByType('resource').map((e) => ({
            name: new URL(e.name).pathname,
            type: e.initiatorType,
            bytes: e.encodedBodySize,
          })),
        };
      },
      {
        selector: client.message,
        expected:
          scenario === 'stream-markdown'
            ? 'Section 54'
            : scenario === 'history-open'
              ? 'Initial active reply.'
              : 'Stable paragraph 159.',
      },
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
      { selector: client.message },
    );
    const input = page.getByRole('textbox', { name: client.inputName, exact: true });
    await input.fill('benchmark draft must survive');
    await input.focus();
    await page.evaluate(
      () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))),
    );
    const before = metricValues(await cdp.send('Performance.getMetrics'));
    const measured = await page.evaluate(
      async ({ selector, row, scenario, packets, interval }) => {
        const target = document.querySelector(scenario === 'session-status' ? row : selector);
        if (!target) throw new Error('Benchmark target not found');
        const prefix = document.querySelector(`${selector} p`);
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
          const last = target.textContent
            .slice(-300)
            .match(/BENCH_\d{5}/g)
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
          if (seen === packets.length - 1) finish();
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
          window.__benchSocket.dispatchEvent(new MessageEvent('message', { data: packets[index].packet }));
        };
        if (scenario === 'stream-burst') {
          // Deliberately one JS task, not a claim about native WebSocket task scheduling.
          for (let index = 0; index < packets.length; index++) deliver(index);
        } else if (packets.length) {
          // Independent deadlines preserve offered load even when the renderer falls behind.
          // Latency includes lateness against that deadline, avoiding coordinated omission.
          await new Promise((done) =>
            packets.forEach((_, index) => {
              setTimeout(
                () => {
                  deliver(index);
                  if (index === packets.length - 1) done();
                },
                Math.max(0, started + interval * (index + 1) - performance.now()),
              );
            }),
          );
        }
        if (packets.length) {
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
        return {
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
        selector: client.message,
        row: client.row,
        scenario,
        packets: scenario === 'history-open' ? [] : eventPackets(scenario, data),
        interval: options.interval,
      },
    );
    const after = metricValues(await cdp.send('Performance.getMetrics'));
    const issues = [];
    if (measured.latencies.length !== (scenario === 'history-open' ? 0 : options.updates))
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
      ...unexpected.map((e) => `Unexpected RPC/network call: ${e}`),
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
        messages: data.messages.length,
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
  for (const client of clients) Object.assign(client, await serve(join(options.out, client.name)));
  browser = await chromium.launch({ headless: true, args: ['--no-sandbox'] });
  environment.browser = browser.version();
  for (const scenario of scenarios) {
    for (const client of clients) {
      console.log(`Warm-up ${client.name}/${scenario}`);
      const result = await attempt(browser, client, scenario);
      warmups.push(result);
      await writeFile(join(options.out, 'warmups.json'), JSON.stringify(warmups, null, 2));
      if (!result.valid) console.error(`Warm-up failed: ${JSON.stringify(result.issues)}`);
    }
    for (let run = 0; run < options.runs; run++) {
      // Alternate order to reduce systematic thermal/load/cache bias.
      for (const client of run % 2 ? [...clients].reverse() : clients) {
        const result = await attempt(browser, client, scenario);
        results.push({ run: run + 1, ...result });
        await writeFile(join(options.out, 'raw.json'), JSON.stringify(results, null, 2));
        console.log(
          `${scenario} ${client.name} #${run + 1}: ${result.valid ? 'PASS' : 'FAIL'} ready=${result.initial?.readyMs.toFixed(1) ?? '-'}ms task=${result.cpu?.TaskDuration.toFixed(1) ?? '-'}ms p95=${percentile(result.measured?.latencies ?? [], 0.95)?.toFixed(2) ?? '-'}ms${result.valid ? '' : ` ${JSON.stringify(result.issues)}`}`,
        );
      }
    }
  }
  const summary = scenarios.flatMap((scenario) =>
    clients.map((client) => {
      const attempts = results.filter((r) => r.client === client.name && r.scenario === scenario);
      const rows = attempts.filter((r) => r.valid);
      return {
        scenario,
        client: client.name,
        runs: attempts.length,
        validRuns: rows.length,
        failedRuns: attempts.length - rows.length,
        warmupFailed: warmups.some((r) => r.client === client.name && r.scenario === scenario && !r.valid),
        readyMs: median(rows.map((r) => r.initial.readyMs)),
        renderedMessages: median(rows.map((r) => r.initial.renderedMessages)),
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
    }),
  );
  await writeFile(
    join(options.out, 'summary.json'),
    JSON.stringify(
      {
        environment,
        builds: clients.map(({ name, buildMs, assets }) => ({ name, buildMs, assets })),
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
  for (const client of clients) if (client.server) await new Promise((done) => client.server.close(done));
}
