// Native Turn/Item fixture for the image-preview browser regression.
const session = 'preview-session',
  branch = 'preview-branch',
  turnId = 'preview-turn';
const project = { id: 'preview-project', directory: '/fixture/preview', name: 'Preview', archived: false };
const started = '2026-01-01T00:00:00Z';
const historyTurns = ['input-turn', 'broken-turn', 'delayed-turn', turnId];
const cursor = (turn_id) => ({ kind: 'end_of_turn', turn_id });
const usage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
const state = (running, parent = cursor('delayed-turn')) => ({
  kind: running ? 'running' : 'finished',
  execution: 'conversation',
  parent,
  started_at: started,
  ...(running ? {} : { finished_at: started, result: { kind: 'stopped', reason: 'end_turn' } }),
  usage,
  consumed_through: null,
});
const turn = (running) => ({
  id: turnId,
  session_id: session,
  branch_id: branch,
  created_at: started,
  state: state(running),
  has_output: true,
});
const textItem = (id, position, text, durability = 'confirmed') => ({
  id,
  turn_id: turnId,
  position,
  durability,
  body: {
    kind: 'message',
    source: { kind: 'assistant' },
    content: [{ kind: 'text', text, truncated: false }],
    submission: null,
    reply_to: null,
    has_detail: false,
  },
});
function fixtureData(running, items) {
  const view = {
    id: session,
    project_id: project.id,
    workspace_id: project.id,
    parent_id: null,
    root_id: session,
    selected_branch_id: branch,
    name: 'root',
    title: 'Image preview fixture',
    model: 'fixture/model',
    profile: null,
    archived: false,
    revision: '1',
    origin: null,
    created_at: started,
    updated_at: started,
    active_turn_id: running ? turnId : null,
    active_started_at: running ? started : null,
    last_result: null,
    queued: 0,
    dispatch_enabled: true,
    bot_enabled: null,
    stopping: false,
    usage,
    current_step: null,
  };
  return {
    sessions: [view],
    branches: [
      {
        id: branch,
        session_id: session,
        fork: null,
        head: running ? { kind: 'running', turn_id: turnId } : { kind: 'fixed', cursor: cursor(turnId) },
      },
    ],
    turns: historyTurns.map((id, index) => ({
      ...turn(id === turnId && running),
      id,
      state: state(id === turnId && running, index ? cursor(historyTurns[index - 1]) : null),
    })),
    items,
    history: {
      branch_id: branch,
      visible_cursor: cursor(turnId),
      visible_ends: historyTurns.map((id) => (id === turnId && running ? null : cursor(id))),
      copy_items:
        !running && items.some((item) => item.turn_id === turnId && item.body.source?.kind === 'assistant')
          ? {
              [turnId]: items
                .filter((item) => item.turn_id === turnId && item.body.source?.kind === 'assistant')
                .at(-1).id,
            }
          : {},
      messages_complete: true,
      turn_ids: historyTurns,
      before: null,
      after: null,
    },
  };
}

export async function previewFixture(page, outside) {
  let running = true,
    socket;
  const subscriptions = new Map();
  const items = [textItem('outside', 0, outside)];
  const attachment = textItem('preview-input', 0, '');
  attachment.turn_id = 'input-turn';
  attachment.body.source = { kind: 'user' };
  attachment.body.submission = {
    original_branch_id: branch,
    original_mode: 'followup',
    queue_order: '2',
    created_at: started,
  };
  attachment.body.content = ['attachment-one', 'attachment-two'].map((alt, content_index) => ({
    kind: 'image',
    alt,
    content_index,
    media_type: 'image/svg+xml',
  }));
  const broken = textItem('preview-broken', 0, '![broken](https://image-preview.invalid/broken.svg)');
  broken.turn_id = 'broken-turn';
  const delayed = textItem(
    'preview-delayed',
    0,
    '![ready](https://image-preview.invalid/ready.svg)\n\n![delayed](https://image-preview.invalid/delayed.svg)',
  );
  delayed.turn_id = 'delayed-turn';
  items.push(attachment, broken, delayed);
  const send = (packet) => socket.send(JSON.stringify({ jsonrpc: '2.0', ...packet }));
  const notify = (method, params) => send({ method, params });
  const event = (change) => {
    for (const scope of subscriptions.values())
      if (scope.kind === 'session' && scope.session_id === session) notify('event', { scope, event: change });
  };
  await page.routeWebSocket('**/rpc', (route) => {
    socket = route;
    route.onMessage((raw) => {
      const parsed = JSON.parse(String(raw));
      for (const { method, params = {}, id } of Array.isArray(parsed) ? parsed : [parsed]) {
        let result = null;
        if (method === 'initialize') result = { protocol_version: 22, instance_id: 'preview-fixture' };
        else if (method === 'subscription/subscribe' || method === 'subscription/unsubscribe') {
          if (!params.scope || Object.keys(params).length !== 1) throw new Error('Invalid subscription');
          const key = JSON.stringify(params.scope);
          if (method === 'subscription/subscribe') subscriptions.set(key, params.scope);
          else subscriptions.delete(key);
        } else if (method === 'project/list') result = [project];
        else if (method === 'project/read') result = project;
        else if (method === 'project/sessions' || method === 'session/collaboration')
          result = fixtureData(running, items).sessions;
        else if (method === 'session/read') result = fixtureData(running, items).sessions[0];
        else if (method === 'session/branches') result = fixtureData(running, items).branches;
        else if (method === 'session/history') {
          const value = fixtureData(running, items);
          const page = { range: value.history, turns: value.turns, items: value.items };
          if (params.position.kind === 'anchor') {
            const turnId = params.position.turn_id;
            const index = page.range.turn_ids.indexOf(turnId);
            if (index < 0) throw new Error(`Unknown history anchor: ${turnId}`);
            const copy = page.range.copy_items?.[turnId];
            result = {
              range: {
                ...page.range,
                turn_ids: [turnId],
                visible_ends: [page.range.visible_ends[index]],
                before: index ? turnId : null,
                after: index + 1 < page.range.turn_ids.length ? turnId : null,
                copy_items: copy ? { [turnId]: copy } : {},
              },
              turns: page.turns.filter((turn) => turn.id === turnId),
              items: page.items.filter((item) => item.turn_id === turnId),
            };
          } else result = page;
        } else if (method === 'session/itemOverviews') {
          if (
            params.observed_session_id !== session ||
            params.session_id !== session ||
            params.branch_id !== branch ||
            params.item_ids.length > 32
          )
            throw new Error('Unexpected itemOverviews target');
          result = items.filter(
            (item) => item.turn_id === params.turn_id && params.item_ids.includes(item.id),
          );
        } else if (method === 'session/timeline')
          result = {
            range: {
              session_id: session,
              turn_id: params.turn_id,
              start: 0,
              end: Math.max(
                0,
                ...items.filter((item) => item.turn_id === params.turn_id).map((item) => item.position + 1),
              ),
              before: null,
              after: null,
            },
            rows: items
              .filter((item) => item.turn_id === params.turn_id)
              .map((item) => ({ kind: 'item', item })),
          };
        else if (method === 'session/queue')
          result = {
            branch_id: params.branch_id,
            after: params.after ?? null,
            turns: [],
            items: [],
            next: null,
          };
        else if (method === 'model/list') result = { current: 'fixture/model', choices: [] };
        else if (method === 'model/defaults') result = { model: 'fixture/model', child_model: null };
        else if (method === 'terminal/list') result = [];
        else if (method !== 'subscription/unsubscribe') {
          send({
            id,
            error: { code: -32000, message: `Unexpected fixture RPC: ${method}`, data: { kind: 'Conflict' } },
          });
          continue;
        }
        send({ id, result });
      }
    });
  });
  const add = (item) => {
    items.push(item);
    event({ kind: 'items_changed', session_id: session, turn_id: turnId, item_ids: [item.id] });
    event({ kind: 'timeline_changed', session_id: session, turn_id: turnId });
  };
  return {
    addText(id, text) {
      const item = textItem(id, 1, text, 'temporary');
      add(item);
      return item;
    },
    update(item, text) {
      item.body.content[0].text = text;
      event({ kind: 'items_changed', session_id: session, turn_id: turnId, item_ids: [item.id] });
    },
    finish(item) {
      item.durability = 'confirmed';
      event({ kind: 'items_changed', session_id: session, turn_id: turnId, item_ids: [item.id] });
      running = false;
      event({ kind: 'turn_changed', session_id: session, turn_id: turnId });
      event({ kind: 'timeline_changed', session_id: session, turn_id: turnId });
    },
  };
}
