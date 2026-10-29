export async function waitForApp(page) {
  await page.waitForFunction(
    () => document.querySelector('.app-shell')?.getAttribute('aria-busy') === 'false',
  );
}

export async function clickNewSession(page) {
  const button = page.locator('.new-session').first();
  await button.locator('..').hover();
  await button.click();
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
    last_result: null,
    queued: 0,
    dispatch_enabled: false,
    stopping: false,
    usage: zeroUsage,
    current_step: null,
    ...values,
  };
}
export async function mockRpc(page, handler) {
  const sockets = new Set();
  await page.routeWebSocket('**/rpc', (socket) => {
    sockets.add(socket);
    socket.onClose(() => sockets.delete(socket));
    socket.onMessage(async (raw) => {
      const request = JSON.parse(String(raw));
      const reply = async (call) => {
        if (!Object.hasOwn(call, 'id')) return null;
        try {
          const result = await handler(call, socket);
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
  const sockets = await mockRpc(page, (call) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 1 };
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
                ? [{ id: 'reasoning', body: { kind: 'reasoning', text: thought, elapsed_seconds: 1 } }]
                : []),
              textPart('output-text', text),
              ...tools.map(toolPart),
            ],
            { parent_id: 'input-entry' },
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
        ? [{ id: 'reasoning', body: { kind: 'reasoning', text: thought, elapsed_seconds: 1 } }]
        : []),
      textPart('output-text', text),
      ...tools.map(toolPart),
    ],
    { parent_id: 'input-entry' },
  );
  render.emit = (message) => {
    for (const socket of sockets) {
      for (const event of [
        { kind: 'message_upsert', message },
        { kind: 'branch', branch: makeBranch(id, message.id) },
      ])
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
    await call('initialize', { protocol_version: 1 });
    return await call(method, params);
  } finally {
    socket.close();
  }
}

export const textPart = (id, text) => ({ id, body: { kind: 'text', text } });
export const toolPart = (call) => ({
  id: call.id,
  body: {
    kind: 'tool',
    call_id: call.id,
    name: call.name,
    progress: { kind: 'finished', input: call.arguments, result: call.result },
  },
});
export function makeMessage(id, sessionId, parts, values = {}) {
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
    source: null,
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
