import assert from 'node:assert/strict';

const toolDetails = new WeakMap();

// Use the browser's actual storage boundary, independent of development/production module URLs.
async function recoveryRecord(page, key, value, write = false) {
  return page.evaluate(
    async ({ key, value, write }) => {
      const database = await new Promise((resolve, reject) => {
        const request = indexedDB.open('ash-recovery', 1);
        request.onupgradeneeded = () => request.result.createObjectStore('recovery');
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      try {
        return await new Promise((resolve, reject) => {
          const transaction = database.transaction('recovery', write ? 'readwrite' : 'readonly');
          const store = transaction.objectStore('recovery');
          const request = write
            ? store.put({ revision: crypto.randomUUID(), value }, key)
            : Array.isArray(key)
              ? key.map((target) => store.get(target))
              : store.get(key);
          transaction.oncomplete = () =>
            resolve(
              write ? value : Array.isArray(request) ? request.map((item) => item.result) : request.result,
            );
          transaction.onabort = () => reject(transaction.error ?? new Error('Recovery transaction aborted'));
          transaction.onerror = () => reject(transaction.error);
        });
      } finally {
        database.close();
      }
    },
    { key, value, write },
  );
}

export async function readRecoveryRecord(page, key) {
  return recoveryRecord(page, key);
}

export async function readRecoveryRecords(page, keys) {
  return recoveryRecord(page, keys);
}

export async function readRecoveryValue(page, key) {
  return (await readRecoveryRecord(page, key))?.value ?? null;
}

export async function seedRecovery(page, key, value) {
  await recoveryRecord(page, key, value, true);
}

export async function waitForRecoveryValue(page, key, matches, timeout = 10000) {
  const deadline = Date.now() + timeout;
  let value;
  do {
    value = await readRecoveryValue(page, key);
    if (matches(value)) return value;
    await new Promise((resolve) => setTimeout(resolve, 20));
  } while (Date.now() < deadline);
  assert.fail(`Recovery value did not match for ${key}: ${JSON.stringify(value)}`);
}

// Abort the real write transaction: a successful put request alone is not durable.
export async function failRecoveryWrites(page, key) {
  await page.evaluate((key) => {
    // The original is always invoked with the store receiver, then restored to its prototype.
    // eslint-disable-next-line @typescript-eslint/unbound-method
    const original = { put: IDBObjectStore.prototype.put };
    IDBObjectStore.prototype.put = function (value, target) {
      const request = original.put.call(this, value, target);
      if (this.name === 'recovery' && target === key)
        request.addEventListener('success', () => this.transaction.abort());
      return request;
    };
    window.restoreInputStorage = () => {
      IDBObjectStore.prototype.put = original.put;
    };
  }, key);
}

export async function waitForApp(page) {
  await page.waitForFunction(
    () => document.querySelector('.app-shell')?.getAttribute('aria-busy') === 'false',
  );
}

export async function clickNewSession(page) {
  const button = page.getByRole('button', { name: /^在 .+ 中新建会话$/ }).first();
  await button.locator('..').hover();
  await button.click();
  await page.waitForURL((url) => /^\/(?:board\/)?projects\/[^/]+$/.test(url.pathname));
}

// Observe PTY output independently of xterm's DOM or WebGL renderer.
export async function trackTerminalOutput(page) {
  await page.addInitScript(() => {
    window.terminalOutput = new WeakMap();
    const NativeWebSocket = window.WebSocket;
    window.WebSocket = class extends NativeWebSocket {
      constructor(...args) {
        super(...args);
        if (new URL(String(args[0]), location.href).pathname !== '/api/workspace/terminal') return;
        const host = document.querySelector('.terminal-pane[data-status="connecting"] .terminal-host');
        if (!host) return;
        const decoder = new TextDecoder();
        this.addEventListener('message', (event) => {
          if (event.data instanceof ArrayBuffer)
            window.terminalOutput.set(
              host,
              (window.terminalOutput.get(host) || '') + decoder.decode(event.data, { stream: true }),
            );
        });
      }
    };
  });
}

export async function openSettings(page, section = '外观') {
  if (await page.locator('#show-settings').isVisible()) await page.locator('#show-settings').click();
  else await page.keyboard.press('Control+,');
  await page.getByRole('tab', { name: section, exact: true }).click();
}

export async function expandProcesses(page) {
  const folded = page.locator('[aria-label="展开过程"]');
  for (let index = 0, count = await folded.count(); index < count; index++) await folded.first().click();
}

export async function selectField(page, label, value) {
  await page.locator(`button[aria-label=${JSON.stringify(label)}]`).click();
  await page
    .getByRole('listbox')
    .locator(`[role="option"][data-key=${JSON.stringify(`option:${value}`)}]`)
    .click();
}

export async function setChecked(checkbox, checked) {
  if ((await checkbox.isChecked()) !== checked) await checkbox.locator('..').locator('label').click();
}

export async function setTheme(page, value) {
  await openSettings(page);
  await selectField(page, '配色', value);
  await page.locator('#close-settings').click();
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
}

export const zeroUsage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
export function makeSession(id, projectId, values = {}) {
  return {
    id,
    project_id: projectId,
    parent_id: null,
    root_id: id,
    name: 'root',
    title: '渲染检查',
    model: 'fixture/coding',
    profile: null,
    archived: false,
    revision: '1',
    origin: null,
    created_at: '2026-10-16T00:00:00.000000000Z',
    updated_at: '2026-10-16T00:00:00.000000000Z',
    selected_branch_id: `${id}-branch`,
    active_message_id: null,
    active_started_at: null,
    last_result: null,
    queued: 0,
    dispatch_enabled: false,
    bot_enabled: null,
    stopping: false,
    usage: zeroUsage,
    current_step: null,
    ...values,
  };
}
export async function mockRpc(page, handler) {
  const sockets = new Set();
  const results = new Map();
  const inputs = new Map();
  sockets.calls = [];
  const baselines = [];
  const processes = new Map();
  const delivered = new WeakMap();
  const processLeases = new WeakMap();
  const knownMessage = (socket, messageId) => {
    let messages = delivered.get(socket);
    if (!messages) delivered.set(socket, (messages = new Map()));
    return messages.get(messageId);
  };
  const messageView = (message) => {
    if (message.overview) return message;
    const parts = message.parts.map((part, position) => {
      const durability =
        part.durability ?? (message.execution?.kind === 'running' ? 'temporary' : 'confirmed');
      const { body } = part;
      if (body.kind === 'reasoning')
        assert.equal(typeof body.finished, 'boolean', 'Reasoning fixture must declare finished');
      if (body.kind === 'tool') {
        assert.ok(body.progress.preview, 'Tool fixture must provide its current protocol preview');
        assert.ok(
          !Object.hasOwn(body.progress, 'input') && !Object.hasOwn(body.progress, 'input_text'),
          'Public tool fixture cannot contain parameters',
        );
        if (body.progress.kind === 'finished') assert.equal(typeof body.progress.result.success, 'boolean');
        const details = toolDetails.get(body.progress);
        const key = `${message.session_id}/${message.id}/${part.id}`;
        if (details && Object.hasOwn(details, 'input'))
          inputs.set(key, { kind: 'available', part_id: part.id, durability, content: details.input });
        if (details?.result)
          results.set(key, { kind: 'available', part_id: part.id, durability, content: details.result });
      }
      return { ...part, position, durability };
    });
    const last = parts.at(-1);
    const outside = parts.filter(
      (part) =>
        message.role === 'user' ||
        message.user_receipts?.some((receipt) => receipt.part_id === part.id) ||
        (part.id === last?.id && part.body.kind === 'text') ||
        (part.body.kind === 'summary' &&
          ['running', 'failed', 'cancelled'].includes(part.body.progress.kind)) ||
        (message.execution?.kind === 'running' &&
          ((part.body.kind === 'reasoning' && !part.body.finished) ||
            (part.body.kind === 'tool' && part.body.progress.kind !== 'finished'))),
    );
    const confirmed = parts.findLast((part) => part.durability === 'confirmed')?.id ?? null;
    const lastText = parts.findLast((part) => part.body.kind === 'text');
    const copy = lastText?.body.text.trim()
      ? {
          session_id: message.session_id,
          message_id: message.id,
          part_id: lastText.id,
          confirmed_through: confirmed,
        }
      : null;
    const tools = parts.filter((part) => part.body.kind === 'tool').length;
    const phase = parts.findLast(
      (part) =>
        !['context', 'received'].includes(part.body.kind) &&
        (!['text', 'reasoning'].includes(part.body.kind) || part.body.text),
    );
    const overview = {
      user_receipts: message.user_receipts ?? [],
      outside: outside.map((part) => part.id),
      process_count: parts.length - outside.length,
      tool_count: tools,
      copy,
      has_output: copy !== null || tools > 0 || parts.some((part) => part.body.kind === 'image'),
      phase:
        message.kind === 'compaction' ||
        (phase?.body.kind === 'summary' && phase.body.progress.kind === 'running')
          ? 'compacting'
          : phase?.body.kind === 'reasoning'
            ? 'thinking'
            : 'working',
    };
    processes.set(`${message.session_id}/${message.id}`, { parts, confirmed });
    return { ...message, parts: outside, overview };
  };
  sockets.messageView = messageView;
  // Emit current wire operations, including only bodies covered by this socket's demand.
  sockets.emitMessage = (socket, message, subscription_id) => {
    const next = messageView(message);
    const publicParts = processes.get(`${message.session_id}/${message.id}`).parts;
    const known = knownMessage(socket, message.id);
    let event;
    if (!known) {
      event = { kind: 'message_baseline', range_id: `fixture-live-${message.id}`, message: next };
      delivered
        .get(socket)
        .set(message.id, new Map(next.parts.map((part) => [part.id, structuredClone(part)])));
    } else {
      const outside = new Set(next.overview.outside);
      const wanted = (part) =>
        outside.has(part.id) ||
        [...(processLeases.get(socket)?.values() ?? [])].some(
          (range) =>
            range.message_id === message.id &&
            part.position >= range.start &&
            (range.after === null || part.position < range.end),
        );
      const baselines = [],
        operations = [];
      const present = new Set(publicParts.map((part) => part.id));
      const removed = [...known.values()]
        .filter((part) => !present.has(part.id) && part.durability === 'temporary')
        .map((part) => part.id);
      if (removed.length) operations.push({ kind: 'remove', part_ids: removed });
      for (const part of publicParts.filter(wanted)) {
        const old = known.get(part.id);
        if (!old) {
          if (outside.has(part.id)) baselines.push(part);
          else operations.push({ kind: 'insert', part: { ...part, durability: 'temporary' } });
        } else if (old.durability === 'temporary') {
          const body = part.body,
            previous = old.body;
          if ((body.kind === 'text' || body.kind === 'reasoning') && body.text !== previous.text) {
            if (!body.text.startsWith(previous.text))
              operations.push({
                kind: 'replace',
                part: {
                  ...part,
                  durability: 'temporary',
                  body: body.kind === 'reasoning' ? { ...body, finished: previous.finished } : body,
                },
              });
            else
              operations.push({
                kind: 'append',
                part_id: part.id,
                offset: previous.text.length,
                text: body.text.slice(previous.text.length),
              });
          }
          if (body.kind === 'reasoning' && body.finished && !previous.finished)
            operations.push({
              kind: 'finish_reasoning',
              part_id: part.id,
              elapsed_seconds: body.elapsed_seconds,
            });
          if (body.kind === 'tool' && body.progress.kind !== previous.progress.kind) {
            if (previous.progress.kind === 'preparing')
              operations.push({ kind: 'start_tool', part_id: part.id, preview: body.progress.preview });
            if (body.progress.kind === 'finished')
              operations.push({
                kind: 'finish_tool',
                part_id: part.id,
                preview: body.progress.preview,
                result: body.progress.result,
              });
          }
          if (body.kind === 'summary' && JSON.stringify(body) !== JSON.stringify(previous))
            operations.push({ kind: 'replace', part: { ...part, durability: 'temporary' } });
        }
        if (part.durability === 'confirmed' && old?.durability !== 'confirmed' && !baselines.includes(part))
          operations.push({ kind: 'confirm', part_ids: [part.id] });
      }
      delivered
        .get(socket)
        .set(message.id, new Map(publicParts.filter(wanted).map((part) => [part.id, structuredClone(part)])));
      event = {
        kind: 'message_update',
        update: {
          session_id: message.session_id,
          message_id: message.id,
          state:
            next.role === 'user'
              ? {
                  role: 'user',
                  mode: next.mode,
                  origin: next.origin,
                  queue_order: next.queue_order,
                  queue: next.queue,
                }
              : { role: next.role, execution: next.execution },
          overview: next.overview,
          parts: baselines,
          operations,
        },
      };
    }
    socket.send(JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id, event } }));
  };

  let snapshotSerial = 0;
  const snapshotView = (snapshot) => {
    const serial = ++snapshotSerial;
    snapshot.history ??= null;
    snapshot.queue_next ??= null;
    snapshot.queue_range_id ??= null;
    snapshot.communications ??= { entries: [], before: null };
    snapshot.messages = (snapshot.messages ?? []).map(messageView);
    if (snapshot.scope.kind === 'session') {
      const queued = snapshot.messages.filter((message) => message.queue?.kind === 'queued');
      if (queued.length) snapshot.queue_range_id ??= `fixture-queue-${serial}`;
      const head = snapshot.branches?.find(
        (branch) =>
          branch.id ===
          snapshot.sessions.find((session) => session.id === snapshot.scope.session_id)?.selected_branch_id,
      )?.head_message_id;
      const path = [],
        seen = new Set();
      let id = head;
      while (id && !seen.has(id)) {
        seen.add(id);
        const message = snapshot.messages.find((message) => message.id === id);
        if (!message) break;
        path.unshift(id);
        id = message.parent_id;
      }
      if (path.length)
        snapshot.history ??= {
          range_id: `fixture-history-${serial}`,
          branch_id: snapshot.sessions.find((session) => session.id === snapshot.scope.session_id)
            ?.selected_branch_id,
          path_head: head,
          start_depth: 0,
          message_ids: path,
          before: null,
          after: null,
        };
      if (!snapshot.communications.entries.length)
        snapshot.communications.entries = snapshot.messages
          .filter((message) => message.origin && message.origin.kind !== 'user')
          .map((message) => ({
            id: message.id,
            session_id: message.session_id,
            source:
              message.origin.kind === 'agent'
                ? message.origin.source
                : message.origin.kind === 'agent_finished'
                  ? message.origin.execution
                  : message.origin.request,
            queue: message.queue,
            created_at: message.created_at,
            text: [...(message.parts.find((part) => part.body.kind === 'text')?.body.text ?? '')]
              .slice(0, 160)
              .join(''),
          }));
    }
    return snapshot;
  };
  await page.routeWebSocket('**/rpc', (socket) => {
    const send = socket.send.bind(socket);
    const remember = (message) => {
      let known = knownMessage(socket, message.id);
      if (!known) delivered.get(socket).set(message.id, (known = new Map()));
      for (const part of message.parts) known.set(part.id, structuredClone(part));
    };
    socket.send = (data) => {
      if (typeof data !== 'string') return send(data);
      const packet = JSON.parse(data);
      for (const item of Array.isArray(packet) ? packet : [packet]) {
        const snapshot = item.params?.snapshot ?? item.result?.snapshot;
        if (snapshot) {
          snapshotView(snapshot);
          snapshot.messages.forEach(remember);
        }
        const page = item.params?.page;
        if (page?.kind === 'history' || page?.kind === 'queue') {
          page.messages = page.messages.map(messageView);
          page.messages.forEach(remember);
        }
        if (page?.kind === 'message') {
          page.message = messageView(page.message);
          remember(page.message);
        }
        const event = item.params?.event;
        if (event?.kind === 'message_baseline') {
          event.message = messageView(event.message);
          remember(event.message);
        }
      }
      return send(JSON.stringify(packet));
    };
    sockets.add(socket);
    socket.onClose(() => sockets.delete(socket));
    socket.onMessage(async (raw) => {
      const request = JSON.parse(String(raw));
      const reply = async (call) => {
        if (!Object.hasOwn(call, 'id')) return null;
        try {
          sockets.calls.push(call);
          const source =
            call.method === 'session/toolResult'
              ? results
              : call.method === 'session/toolInput'
                ? inputs
                : undefined;
          if (call.method === 'session/process') {
            const { session_id, message_id, position, subscription_id, request_id } = call.params;
            const execution = processes.get(`${session_id}/${message_id}`);
            if (!execution) throw new Error('process fixture not found');
            const { parts, confirmed } = execution;
            const anchor =
              position.kind === 'latest'
                ? parts.length
                : parts.findIndex((part) => part.id === position.cursor.part_id);
            if (
              anchor < 0 ||
              (position.cursor &&
                (position.cursor.session_id !== session_id || position.cursor.message_id !== message_id))
            )
              throw new Error('invalid process cursor');
            const forward = position.kind === 'after' || position.kind === 'anchor';
            const candidates = forward
              ? parts.slice(anchor + (position.kind === 'after' ? 1 : 0))
              : parts
                  .slice(
                    0,
                    position.kind === 'latest' ? parts.length : anchor + (position.kind === 'anchor' ? 1 : 0),
                  )
                  .reverse();
            const selected = [];
            let bytes = 0;
            for (const part of candidates) {
              const size = Buffer.byteLength(JSON.stringify(part));
              if (selected.length && (selected.length >= 50 || bytes + size > 256 * 1024)) break;
              if (size > 8 * 1024 * 1024)
                throw Object.assign(new Error('process part too large'), { kind: 'MessageTooLarge' });
              selected.push(part);
              bytes += size;
            }
            if (!forward) selected.reverse();
            const cursor = (part) => ({
              session_id,
              message_id,
              part_id: part.id,
              confirmed_through: confirmed,
            });
            const first = selected[0],
              last = selected.at(-1);
            const range = {
              range_id: `fixture-process-${++snapshotSerial}`,
              session_id,
              message_id,
              start: first?.position ?? parts.length,
              end: last ? last.position + 1 : parts.length,
              before: first && first.position > 0 ? cursor(first) : null,
              after: last && last.position < parts.length - 1 ? cursor(last) : null,
            };
            let leases = processLeases.get(socket);
            if (!leases) processLeases.set(socket, (leases = new Map()));
            leases.set(range.range_id, range);
            const known = knownMessage(socket, message_id);
            if (known) for (const part of selected) known.set(part.id, structuredClone(part));
            socket.send(
              JSON.stringify({
                jsonrpc: '2.0',
                method: 'page',
                params: {
                  subscription_id,
                  request_id,
                  page: { kind: 'process', range, parts: selected },
                },
              }),
            );
            return { jsonrpc: '2.0', id: call.id, result: null };
          }
          if (call.method === 'subscription/releaseRange') {
            processLeases.get(socket)?.delete(call.params.range_id);
            return { jsonrpc: '2.0', id: call.id, result: null };
          }
          let result = source?.get(
            `${call.params.session_id}/${call.params.message_id}/${call.params.part_id}`,
          );
          if (result === undefined) result = await handler(call, socket);
          if (call.method === 'subscription/subscribe' && result?.snapshot) {
            const { snapshot, subscription_id } = result;
            snapshotView(snapshot);
            baselines.push({ socket, subscription_id, snapshot });
            result = { subscription_id };
          }
          return { jsonrpc: '2.0', id: call.id, result };
        } catch (error) {
          return {
            jsonrpc: '2.0',
            id: call.id,
            error: { code: -32000, message: error.message, data: { kind: error.kind || 'Conflict' } },
          };
        }
      };
      if (Array.isArray(request)) {
        const results = (await Promise.all(request.map(reply))).filter(Boolean);
        if (results.length) socket.send(JSON.stringify(results));
      } else {
        const response = await reply(request);
        if (response) socket.send(JSON.stringify(response));
      }
      for (const baseline of baselines.splice(0))
        baseline.socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'snapshot',
            params: { subscription_id: baseline.subscription_id, snapshot: baseline.snapshot },
          }),
        );
    });
  });
  return sockets;
}
// The current wire contract drives real Solid components; resource HTTP routes stay real.
export async function mockConversation(
  page,
  text,
  { directory = '/fixture/render', id = 'render-session', tools = [], thought, summary = null } = {},
) {
  const project = { id: 'render-project', directory, name: 'Render fixture', archived: false };
  const view = makeSession(id, project.id, { last_result: { kind: 'stopped', reason: 'end_turn' } });
  await page.addInitScript(
    ({ project, id }) => {
      if (window.top !== window) return;
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id }));
    },
    { project, id },
  );
  let registration = 0;
  const fixtureTerminals = [];
  const sockets = await mockRpc(page, (call) => {
    switch (call.method) {
      case 'terminal/list':
        return fixtureTerminals;
      case 'terminal/create': {
        const terminal = {
          id: call.params.terminal_id,
          project_id: call.params.project_id,
          title: `终端 ${fixtureTerminals.length + 1}`,
        };
        fixtureTerminals.push(terminal);
        return terminal;
      }
      case 'terminal/stop': {
        const index = fixtureTerminals.findIndex((terminal) => terminal.id === call.params.terminal_id);
        if (index >= 0) fixtureTerminals.splice(index, 1);
        return null;
      }
      case 'initialize':
        return { protocol_version: 12, instance_id: 'fixture-instance' };
      case 'model/defaults':
        return { model: 'fixture/coding', child_model: null };
      case 'model/list':
        return {
          current: 'fixture/coding',
          choices: [
            { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true },
          ],
        };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const messages = [
          makeMessage('input-entry', id, [textPart('input-text', '检查渲染效果')], {
            role: 'user',
            queue_order: '1',
            queue: { kind: 'claimed', by: 'output-entry' },
            execution: null,
          }),
          makeMessage(
            'output-entry',
            id,
            [
              ...(thought
                ? [
                    {
                      id: 'reasoning',
                      body: { kind: 'reasoning', text: thought, elapsed_seconds: 1, finished: true },
                    },
                  ]
                : []),
              textPart('output-text', text),
              ...tools.map(toolPart),
            ],
            {
              parent_id: 'input-entry',
              reply_to: { session_id: id, message_id: 'input-entry', part_id: null },
            },
          ),
          ...(summary
            ? [
                makeMessage(
                  'summary-entry',
                  id,
                  [
                    {
                      id: 'summary',
                      body: {
                        kind: 'summary',
                        progress: {
                          kind: 'finished',
                          elapsed_seconds: 0,
                          text: summary,
                          covered_through: 'input-entry',
                          covered_part: null,
                        },
                      },
                    },
                  ],
                  { role: 'system', kind: 'compaction', parent_id: 'output-entry' },
                ),
              ]
            : []),
        ];
        return {
          subscription_id: String(++registration),
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [project] : [],
            sessions: scope.kind === 'projects' ? [] : [view],
            messages: scope.kind === 'session' ? messages : [],
            branches: scope.kind === 'session' ? [makeBranch(id, messages.at(-1).id)] : [],
          },
        };
      }
      default:
        throw new Error(`Unexpected fixture RPC: ${call.method}`);
    }
  });
  const render = async (next) => {
    text = next;
    await page.reload();
    await waitForApp(page);
    await page.locator('.markdown:visible').first().waitFor();
  };
  render.sockets = sockets;
  render.message = makeMessage(
    'output-entry',
    id,
    [
      ...(thought
        ? [
            {
              id: 'reasoning',
              body: { kind: 'reasoning', text: thought, elapsed_seconds: 1, finished: true },
            },
          ]
        : []),
      textPart('output-text', text),
      ...tools.map(toolPart),
    ],
    { parent_id: 'input-entry', reply_to: { session_id: id, message_id: 'input-entry', part_id: null } },
  );
  render.emit = (message) => {
    for (const socket of sockets) {
      sockets.emitMessage(socket, message, '3');
      for (const event of [{ kind: 'branch', branch: makeBranch(id, message.id) }])
        socket.send(
          JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: '3', event } }),
        );
    }
  };
  return render;
}
export async function rpcCall(base, method, params = {}) {
  const socket = new WebSocket(base.replace(/^http/, 'ws') + '/rpc');
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  let serial = 0;
  const call = (method, params) =>
    new Promise((resolve, reject) => {
      const id = ++serial;
      socket.onmessage = (event) => {
        const result = JSON.parse(event.data);
        if (result.id !== id) return;
        if (result.error) reject(new Error(result.error.message));
        else resolve(result.result);
      };
      socket.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
    });
  try {
    await call('initialize', { protocol_version: 12 });
    return await call(method, params);
  } finally {
    socket.close();
  }
}

export const textPart = (id, text) => ({ id, body: { kind: 'text', text } });
/** Construct a current public Part and register separate private detail fixtures. */
export function toolPart({ id, name, preview, input, result, phase = result ? 'finished' : 'running' }) {
  assert.ok(preview, `Tool ${name} requires an explicit preview`);
  if (result)
    assert.ok(!Object.hasOwn(result, 'messages'), 'Tool result fixture cannot contain legacy messages');
  const progress = {
    kind: phase,
    preview,
    ...(phase === 'finished' ? { result: { success: result.kind === 'ok' } } : {}),
  };
  const part = { id, body: { kind: 'tool', call_id: id, name, progress } };
  toolDetails.set(progress, { ...(phase !== 'preparing' ? { input } : {}), result });
  return part;
}

/** A fixture value, without deriving presentation from tool names or private parameters. */
export function toolPreview(description = '', resource = null, changes = null) {
  return { description, resource, changes };
}

export function makeMessage(id, sessionId, parts, values = {}) {
  assert.ok(!Object.hasOwn(values, 'changes'), 'Message fixture cannot contain legacy execution changes');
  return {
    id,
    session_id: sessionId,
    branch_id: `${sessionId}-branch`,
    parent_id: null,
    role: 'assistant',
    kind: 'normal',
    parts,
    queue: null,
    queue_order: null,
    mode: values.role === 'user' ? 'followup' : null,
    origin: values.role === 'user' ? { kind: 'user' } : null,
    reply_to: null,
    created_at: '',
    execution: {
      kind: 'finished',
      started_at: '',
      finished_at: '',
      usage: zeroUsage,
      result: { kind: 'stopped', reason: 'end_turn' },
    },
    ...values,
  };
}
export const makeBranch = (sessionId, head) => ({
  id: `${sessionId}-branch`,
  session_id: sessionId,
  fork_message_id: null,
  head_message_id: head,
});
