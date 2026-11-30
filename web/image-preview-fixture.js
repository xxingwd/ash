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
function snapshot(scope, running, items) {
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
    scope,
    projects: scope.kind === 'projects' || scope.kind === 'session' ? [project] : [],
    sessions: scope.kind === 'projects' ? [] : [view],
    branches:
      scope.kind === 'session'
        ? [
            {
              id: branch,
              session_id: session,
              fork: null,
              head: running
                ? { kind: 'running', turn_id: turnId }
                : { kind: 'fixed', cursor: cursor(turnId) },
            },
          ]
        : [],
    turns:
      scope.kind === 'session'
        ? historyTurns.map((id, index) => ({
            ...turn(id === turnId && running),
            id,
            state: state(id === turnId && running, index ? cursor(historyTurns[index - 1]) : null),
          }))
        : [],
    items: scope.kind === 'session' ? items : [],
    history:
      scope.kind === 'session'
        ? {
            range_id: 'history',
            branch_id: branch,
            visible_cursor: cursor(turnId),
            visible_ends: historyTurns.map(cursor),
            messages_complete: true,
            turn_ids: historyTurns,
            before: null,
            after: null,
          }
        : null,
    queue_next: null,
    queue_range_id: null,
  };
}

export async function previewFixture(page, outside) {
  let running = true,
    serial = 0,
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
    for (const [id, scope] of subscriptions)
      if (scope.kind === 'session' && scope.session_id === session)
        notify('event', { subscription_id: id, event: change });
  };
  await page.routeWebSocket('**/rpc', (route) => {
    socket = route;
    route.onMessage((raw) => {
      const parsed = JSON.parse(String(raw));
      for (const { method, params = {}, id } of Array.isArray(parsed) ? parsed : [parsed]) {
        let result = null,
          post;
        if (method === 'initialize')
          result = { protocol_version: params.protocol_version, instance_id: 'preview-fixture' };
        else if (method === 'subscription/subscribe') {
          const subscription_id = String(++serial);
          subscriptions.set(subscription_id, params.scope);
          result = { subscription_id };
          post = () =>
            notify('snapshot', { subscription_id, snapshot: snapshot(params.scope, running, items) });
        } else if (method === 'session/timeline')
          post = () =>
            notify('page', {
              subscription_id: params.subscription_id,
              request_id: params.request_id,
              page: {
                kind: 'timeline',
                page: {
                  range: {
                    range_id: `timeline-${++serial}`,
                    session_id: session,
                    turn_id: params.turn_id,
                    start: 0,
                    end: Math.max(
                      0,
                      ...items
                        .filter((item) => item.turn_id === params.turn_id)
                        .map((item) => item.position + 1),
                    ),
                    before: null,
                    after: null,
                  },
                  rows: items
                    .filter((item) => item.turn_id === params.turn_id)
                    .map((item) => ({ kind: 'item', item })),
                },
              },
            });
        else if (method === 'model/list') result = { current: 'fixture/model', choices: [] };
        else if (method === 'model/defaults') result = { model: 'fixture/model', child_model: null };
        else if (method === 'terminal/list') result = [];
        else if (!['subscription/unsubscribe', 'subscription/releaseRange'].includes(method)) {
          send({
            id,
            error: { code: -32000, message: `Unexpected fixture RPC: ${method}`, data: { kind: 'Conflict' } },
          });
          continue;
        }
        send({ id, result });
        post?.();
      }
    });
  });
  const add = (item) => {
    items.push(item);
    event({ kind: 'item_update', update: { session_id: session, turn_id: turnId, item } });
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
      event({ kind: 'item_update', update: { session_id: session, turn_id: turnId, item } });
    },
    finish(item) {
      item.durability = 'confirmed';
      event({ kind: 'item_update', update: { session_id: session, turn_id: turnId, item } });
      running = false;
      event({
        kind: 'turn_update',
        update: {
          session_id: session,
          turn_id: turnId,
          state: state(false),
          has_output: true,
          copy_item_id: item.id,
        },
      });
      event({ kind: 'timeline_changed', session_id: session, turn_id: turnId });
    },
  };
}
