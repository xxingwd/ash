import assert from 'node:assert/strict';
const date = '2026-12-08T00:00:00Z';
const baseSession = {
  id: 'session',
  root_id: 'session',
  parent_id: null,
  project_id: 'render-project',
  selected_branch_id: 'branch',
  name: 'Fixture conversation',
  title: null,
  model: 'fixture/model',
  archived: false,
  created_at: date,
  updated_at: date,
  usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  queued: 0,
  child_count: 0,
  current_step: null,
  status: 'idle',
  active_started_at: null,
  last_result: null,
};

export async function mockTextConversation(
  page,
  text,
  {
    directory = '/fixture/render',
    id = 'render-session',
    tool,
    thought,
    streaming = false,
    history = [],
    liveId = 'live',
  } = {},
) {
  const session = { ...baseSession, id, root_id: id };
  const project = { id: session.project_id, name: 'Render fixture', directory, archived: false };
  const items = [];
  const details = new Map();
  function append(item, detail) {
    items.push({ ...item, position: String(items.length + 1) });
    if (detail) details.set(item.id, { kind: item.kind, item_id: item.id, ...detail });
  }
  if (thought)
    append(
      { id: thought.id, kind: 'reasoning', phase: 'finished', preview: thought.text, elapsed_seconds: 1 },
      { text: thought.text, elapsed_seconds: 1 },
    );
  if (tool)
    append(
      {
        id: tool.id,
        kind: 'tool',
        call_id: tool.id,
        name: tool.name,
        preview: tool.preview,
        phase: 'finished',
        resource: tool.resource ?? null,
        waiting_for_agent: false,
      },
      { input: tool.input, result: { kind: 'output', text: tool.output } },
    );
  const answer = {
    id: `${id}-output`,
    kind: 'message',
    source: { kind: 'assistant' },
    content: [{ kind: 'text', text, truncated: false }],
    reply_to: null,
    submission: null,
  };
  append(answer);
  for (const item of history) append(item);
  const through = items.at(-1).position;
  let liveSocket;
  let seq = 0;
  const calls = [];
  await page.addInitScript((id) => {
    if (window.top === window) localStorage.setItem('ash.last-session', JSON.stringify({ id }));
  }, id);
  await page.routeWebSocket('**/rpc', (socket) => {
    socket.onMessage((raw) => {
      const call = JSON.parse(raw);
      calls.push(call);
      const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
      switch (call.method) {
        case 'initialize':
          return reply({ instance_id: 'fixture', protocol_version: 24, host_resources: true });
        case 'model/list':
          return reply({
            current: session.model,
            choices: [
              { id: session.model, name: 'Fixture model', provider: 'fixture', current: true, recent: false },
            ],
          });
        case 'session/read':
          return reply(session);
        case 'watch/open':
          if (call.params.kind === 'catalog')
            return reply({
              watch_id: 'catalog',
              seq: '0',
              bots: [],
              projects: [project],
              sessions: [session],
            });
          assert.equal(call.params.session_id, id);
          liveSocket = socket;
          return reply({
            watch_id: 'session',
            seq: '0',
            live_items: [],
            state: {
              session,
              revision: '1',
              members: [],
              tasks: [],
              history_head: through,
              tail_closed: true,
              execution_id: null,
              held_input_ids: [],
              retry: null,
              queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
            },
          });
        case 'session/history':
          return reply({ items, through, more: false });
        case 'session/itemDetail': {
          const detail = details.get(call.params.item_id);
          assert.ok(detail);
          return reply(detail);
        }
        case 'session/copyTarget':
          return reply({ item_id: answer.id, index: 0 });
        case 'watch/close':
          return reply(null);
        default:
          assert.fail(`Unexpected RPC ${call.method}`);
      }
    });
  });
  if (!streaming) return calls;
  const message = (text) => ({
    ...answer,
    id: liveId,
    position: String(items.length + 1),
    content: [{ kind: 'text', text, truncated: false }],
  });
  let prefix;
  return (text, complete = false) => {
    const events = [];
    if (prefix === undefined) {
      events.push(
        { type: 'execution.updated', execution_id: 'execution', held_input_ids: [], retry: null },
        {
          type: 'session.updated',
          session: { ...session, status: 'running', active_started_at: date },
          revision: '2',
        },
        { type: 'tail.updated', closed: false },
        { type: 'message.started', item: { ...message(text), open_text: [0] } },
      );
    } else if (text !== prefix) {
      assert.ok(text.startsWith(prefix));
      events.push({
        type: 'message.delta',
        item_id: liveId,
        index: 0,
        from_bytes: Buffer.byteLength(prefix),
        delta: text.slice(prefix.length),
      });
    }
    if (complete)
      events.push(
        { type: 'message.ended', item: message(text) },
        { type: 'tail.updated', closed: true },
        { type: 'execution.updated', execution_id: null, held_input_ids: [], retry: null },
        { type: 'session.updated', session, revision: '3' },
      );
    prefix = text;
    liveSocket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'watch.events',
        params: { watch_id: 'session', seq: String(++seq), events },
      }),
    );
  };
}
