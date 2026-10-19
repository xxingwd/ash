export async function waitForApp(page) {
  await page.waitForFunction(() => document.querySelector('.app-shell').getAttribute('aria-busy') === 'false');
}

export async function openSettings(page, section = '外观') {
  if (await page.locator('#show-settings').isVisible()) await page.locator('#show-settings').click();
  else await page.keyboard.press('Control+,');
  await page.getByRole('tab', { name: section, exact: true }).click();
}

export async function setTheme(page, value) {
  await openSettings(page);
  await page.getByLabel('配色', { exact: true }).selectOption(value);
  await page.locator('#close-settings').click();
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
}

export const zeroUsage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
export function makeSession(id, projectId, values = {}) {
  return { id, project_id: projectId, parent_id: null, root_id: id, name: 'root', title: '渲染检查', model: 'fixture/coding', profile: null, archived: false, revision: '1', origin: null, created_at: '2026-10-16T00:00:00Z', active_turn: null, last_turn: null, queued: 0, dispatch_enabled: false, stopping: false, usage: zeroUsage, ...values };
}
export async function mockRpc(page, handler) {
  const sockets = new Set();
  await page.routeWebSocket('**/rpc', socket => {
    sockets.add(socket);
    socket.onClose(() => sockets.delete(socket));
    socket.onMessage(async raw => {
      const request = JSON.parse(String(raw));
      const reply = async call => {
        if (!Object.hasOwn(call, 'id')) return null;
        try {
          const result = await handler(call, socket);
          return { jsonrpc: '2.0', id: call.id, result };
        } catch (error) { return { jsonrpc: '2.0', id: call.id, error: {code: -32000, message: error.message, data: {kind: error.kind || 'Conflict'}} }; }
      };
      if (Array.isArray(request)) { const results = (await Promise.all(request.map(reply))).filter(Boolean); if (results.length) socket.send(JSON.stringify(results)); }
      else { const response = await reply(request); if (response) socket.send(JSON.stringify(response)); }
    });
  });
  return sockets;
}
// The current wire contract drives real Solid components; resource HTTP routes stay real.
export async function mockConversation(page, text, { directory = '/fixture/render', id = 'render-session', tools = [], thought, summary = null } = {}) {
  const project = {id: 'render-project', directory, name: 'Render fixture', archived: false};
  const turn = {id: 'render-turn', session_id: id, kind: 'input', started_at: '2026-10-16T00:00:00Z', result: {kind: 'stopped', reason: 'EndTurn'}, confirmed_usage: zeroUsage};
  const view = makeSession(id, project.id, {last_turn: turn});
  await page.addInitScript(({ project, id }) => {
    if (window.top !== window) return;
    localStorage.setItem('ash.last-session', JSON.stringify({project: project.id, id}));
  }, {project, id});
  let registration = 0;
  const sockets = await mockRpc(page, call => {
    switch (call.method) {
      case 'initialize': return {protocol_version: 1};
      case 'model/list': return {current: 'fixture/coding', choices: [{id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true}]};
      case 'subscription/unsubscribe': return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const entries = [
          {id: 'input-entry', session_id: id, created_at: '', discarded_at: null, body: {kind: 'input', source: {kind: 'user'}, in_reply_to: null, input: {content: [{kind: 'text', text: '检查渲染效果'}]}, queue_order: '1', processing: {kind: 'turn', turn_id: turn.id, history_seq: '1'}}},
          {id: 'output-entry', session_id: id, created_at: '', discarded_at: null, body: {kind: 'output', turn_id: turn.id, history_seq: '2', items: [...(thought ? [{kind: 'thought', text: thought, elapsed_seconds: 1}] : []), {kind: 'text', text}, ...tools.map(call => ({kind: 'tool_call', call}))]}},
          ...(summary ? [{id: 'summary-entry', session_id: id, created_at: '', discarded_at: null, body: {kind: 'summary', turn_id: turn.id, history_seq: '3', covered_through: '0', text: summary}}] : []),
        ];
        return {subscription_id: String(++registration), snapshot: {scope, projects: scope.kind === 'projects' ? [project] : [], sessions: scope.kind === 'projects' ? [] : [view], entries: scope.kind === 'session' ? entries : [], turns: scope.kind === 'session' ? [turn] : [], previews: []}};
      }
      default: throw new Error(`Unexpected fixture RPC: ${call.method}`);
    }
  });
  const render = async next => { text = next; await page.reload(); await waitForApp(page); await page.locator('.markdown:visible').first().waitFor(); };
  render.sockets = sockets;
  return render;
}
export async function rpcCall(base, method, params = {}) {
  const socket = new WebSocket(base.replace(/^http/, 'ws') + '/rpc');
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
  let serial = 0;
  const call = (method, params) => new Promise((resolve, reject) => {
    const id = ++serial;
    socket.onmessage = event => { const result = JSON.parse(event.data); if (result.id !== id) return; if (result.error) reject(new Error(result.error.message)); else resolve(result.result); };
    socket.send(JSON.stringify({jsonrpc:'2.0', id, method, params}));
  });
  try { await call('initialize', {protocol_version: 1}); return await call(method, params); }
  finally { socket.close(); }
}
