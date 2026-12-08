import assert from 'node:assert/strict';
import { notifyChange, mockTurnRpc } from './rpc.js';
import { makeTurnSession, turnFixture, zeroUsage } from './turn.js';

export const renderSessionId = 'render-session';
const started = '2026-10-16T00:00:00.000000000Z';
const result = { kind: 'stopped', reason: 'end_turn' };
const endOf = (turn) => ({ kind: 'end_of_turn', turn_id: turn.id });
const cursor = (item) => ({ turn_id: item.turn_id, item_id: item.id, position: item.position });
const isProcess = (item) => ['tool', 'reasoning', 'summary', 'context'].includes(item.body.kind);
const stats = (items) => ({
  tool_calls: items.filter((item) => item.body.kind === 'tool').length,
  edited_files: new Set(
    items
      .filter((item) => item.body.resource?.kind === 'edit' && item.body.phase === 'finished')
      .map((item) => item.body.resource.path),
  ).size,
  coverage: 'complete',
});

export function conversationTurn(
  id,
  {
    sessionId = renderSessionId,
    parent = null,
    running = false,
    hasOutput = true,
    execution = 'conversation',
  } = {},
) {
  return {
    id,
    session_id: sessionId,
    branch_id: `${sessionId}-branch`,
    created_at: started,
    state: {
      kind: running ? 'running' : 'finished',
      execution,
      parent,
      started_at: started,
      ...(running ? {} : { result, finished_at: started }),
      usage: zeroUsage,
      consumed_through: null,
    },
    has_output: hasOutput,
  };
}

export function conversationItem(turnId, id, position, body, durability = 'confirmed') {
  return { id, turn_id: turnId, position, body, durability };
}

export function messageItem(turnId, id, position, text, body = {}, durability = 'confirmed') {
  return conversationItem(
    turnId,
    id,
    position,
    {
      kind: 'message',
      source: { kind: 'assistant' },
      content: [{ kind: 'text', text, truncated: false }],
      submission: null,
      reply_to: null,
      has_detail: false,
      ...body,
    },
    durability,
  );
}

export function toolItem(
  turnId,
  id,
  position,
  { name, description = '', resource = null, phase = 'finished', input = null, result = null },
) {
  const call_id = `call-${id}`;
  const durability = phase === 'running' || phase === 'preparing' ? 'temporary' : 'confirmed';
  return {
    item: conversationItem(
      turnId,
      id,
      position,
      { kind: 'tool', call_id, name, description, resource, phase, waiting_for_agent: false },
      durability,
    ),
    detail: conversationItem(
      turnId,
      id,
      position,
      { kind: 'tool', call_id, name, input, result },
      durability,
    ),
  };
}

export function mockTextConversation(page, text, { directory, id = renderSessionId } = {}) {
  const turn = conversationTurn(`${id}-turn`, { sessionId: id });
  const answer = messageItem(turn.id, `${id}-output`, 0, text);
  if (text.length <= 4096)
    return mockTurnConversation(page, { id, directory, turns: [turn], items: [answer] });
  const { has_detail: _preview, ...body } = answer.body;
  const preview = messageItem(turn.id, answer.id, 0, '', {
    content: [{ kind: 'text', text: text.slice(0, 4096), truncated: true }],
    has_detail: true,
  });
  return mockTurnConversation(page, {
    id,
    directory,
    turns: [turn],
    items: [preview],
    details: [{ ...answer, body }],
  });
}

// Tests supply wire DTOs directly. Mutating the fixture arrays changes later reads;
// live changes still require explicit events, as on the real socket.
export async function mockTurnConversation(
  page,
  {
    id = renderSessionId,
    directory = '/fixture/render',
    session: overrides = {},
    relatedSessions = [],
    turns = [],
    items = [],
    details = [],
    handle,
  } = {},
) {
  const project = { id: 'render-project', directory, name: 'Render fixture', archived: false };
  const session = makeTurnSession(id, project.id, { last_result: result, ...overrides });
  await page.addInitScript((id) => {
    if (window.top === window) localStorage.setItem('ash.last-session', JSON.stringify({ id }));
  }, id);
  const turnItems = (turnId) =>
    items.filter((item) => item.turn_id === turnId).sort((a, b) => a.position - b.position);
  const snapshot = (scope) => {
    const metadata = turnFixture(scope, [project], [session, ...relatedSessions]);
    if (scope.kind === 'session' && scope.session_id === id && turns.length) {
      const last = turns.at(-1);
      metadata.branches[0].head =
        last.state.kind === 'running'
          ? { kind: 'running', turn_id: last.id }
          : { kind: 'fixed', cursor: endOf(last) };
    }
    return metadata;
  };
  const history = (position) => {
    const last = turns.at(-1);
    const visible = last ? endOf(last) : null;
    const index = position.kind === 'anchor' ? turns.findIndex((turn) => turn.id === position.turn_id) : -1;
    if (position.kind === 'anchor')
      assert.notEqual(index, -1, `Unexpected history anchor: ${position.turn_id}`);
    const selected = index < 0 ? turns : turns.slice(index, index + 1);
    const selectedIds = new Set(selected.map((turn) => turn.id));
    return {
      turns: selected.map((turn) => ({ stats: stats(turnItems(turn.id)), ...turn })),
      items: items.filter((item) => selectedIds.has(item.turn_id) && !isProcess(item)),
      range: {
        branch_id: session.selected_branch_id,
        visible_cursor: visible,
        visible_ends: selected.map((turn) => (turn.state.kind === 'running' ? null : endOf(turn))),
        messages_complete: true,
        turn_ids: selected.map((turn) => turn.id),
        before: index > 0 ? selected[0].id : null,
        after: index >= 0 && index + 1 < turns.length ? selected[0].id : null,
        copy_items: Object.fromEntries(
          selected.flatMap((turn) => {
            const last = turnItems(turn.id).findLast(
              (item) => item.body.kind === 'message' && item.body.source.kind === 'assistant',
            );
            return last?.body.content.some((part) => part.text?.trim()) ? [[turn.id, last.id]] : [];
          }),
        ),
      },
    };
  };
  const terminals = [];
  const observations = new Map();
  const sockets = await mockTurnRpc(
    page,
    async (call, socket, rpcState) => {
      const { method, params } = call;
      if (handle) {
        const response = await handle(call, socket, rpcState);
        if (response !== undefined) return response;
      }
      const range = (values) => ({
        session_id: id,
        turn_id: params.turn_id,
        start: values[0]?.position ?? 0,
        end: (values.at(-1)?.position ?? -1) + 1,
        before: null,
        after: null,
      });
      switch (method) {
        case 'terminal/list':
          return terminals;
        case 'terminal/create': {
          const terminal = {
            id: params.terminal_id,
            project_id: params.project_id,
            title: `终端 ${terminals.length + 1}`,
          };
          terminals.push(terminal);
          return terminal;
        }
        case 'terminal/stop': {
          const index = terminals.findIndex((terminal) => terminal.id === params.terminal_id);
          if (index >= 0) terminals.splice(index, 1);
          return null;
        }
        case 'model/defaults':
          return { model: session.model, child_model: null };
        case 'model/list':
          return {
            current: session.model,
            choices: [
              { id: session.model, name: 'Fixture', provider: 'fixture', current: true, recent: true },
            ],
          };
        case 'subscription/unsubscribe':
          observations.delete(JSON.stringify(params.scope));
          return null;
        case 'subscription/subscribe': {
          const scopeKey = JSON.stringify(params.scope);
          observations.set(scopeKey, { socket, scope: params.scope });
          rpcState.seed(snapshot(params.scope));
          return null;
        }
        case 'session/history': {
          const target = [session, ...relatedSessions].find((value) => value.id === params.session_id);
          assert.ok(target, `Unexpected history session: ${params.session_id}`);
          assert.equal(params.branch_id, target.selected_branch_id);
          assert.ok(['latest', 'anchor'].includes(params.position.kind));
          if (params.position.kind === 'anchor') assert.equal(params.limit, 1);
          if (target.id !== id)
            return {
              range: {
                branch_id: params.branch_id,
                visible_cursor: null,
                visible_ends: [],
                messages_complete: true,
                turn_ids: [],
                before: null,
                after: null,
              },
              turns: [],
              items: [],
            };
          return history(params.position);
        }
        case 'session/itemOverviews': {
          assert.deepEqual(Object.keys(params).sort(), [
            'branch_id',
            'item_ids',
            'observed_session_id',
            'session_id',
            'turn_id',
          ]);
          assert.equal(params.observed_session_id, id);
          assert.equal(params.session_id, id);
          assert.equal(params.branch_id, session.selected_branch_id);
          assert.ok(params.item_ids.length > 0 && params.item_ids.length <= 32);
          return turnItems(params.turn_id).filter((item) => params.item_ids.includes(item.id));
        }
        case 'session/timeline': {
          assert.deepEqual(Object.keys(params).sort(), [
            'branch_id',
            'observed_session_id',
            'position',
            'session_id',
            'turn_id',
          ]);
          assert.equal(params.observed_session_id, id);
          assert.equal(params.session_id, id);
          assert.equal(params.branch_id, session.selected_branch_id);
          const values = turnItems(params.turn_id);
          const rows = [];
          let group = [];
          const flush = () => {
            if (!group.length) return;
            const hasActiveTool = group.some(
              ({ body }) => body.kind === 'tool' && (body.phase === 'preparing' || body.phase === 'running'),
            );
            const latest = group.findLast(({ body }) => body.kind === 'tool')?.body;
            rows.push({
              kind: 'group',
              start: cursor(group[0]),
              end: cursor(group.at(-1)),
              item_count: group.length,
              stats: stats(group),
              active:
                hasActiveTool ||
                group.some(({ body, durability }) => body.kind !== 'tool' && durability === 'temporary'),
              tool_preview: latest
                ? { name: latest.name, description: latest.description, phase: latest.phase }
                : null,
              failed: group.some((item) => item.body.phase === 'failed'),
            });
            group = [];
          };
          for (const item of values) {
            if (isProcess(item)) group.push(item);
            else {
              flush();
              rows.push({ kind: 'item', item });
            }
          }
          flush();
          return { range: range(values), rows };
        }
        case 'session/groupItems': {
          assert.deepEqual(Object.keys(params).sort(), [
            'branch_id',
            'group',
            'observed_session_id',
            'position',
            'session_id',
            'turn_id',
          ]);
          assert.equal(params.observed_session_id, id);
          assert.equal(params.session_id, id);
          assert.equal(params.branch_id, session.selected_branch_id);
          const { start, end } = params.group;
          const values = turnItems(params.turn_id).filter(
            (item) => item.position >= start.position && item.position <= end.position,
          );
          return { range: range(values), items: values };
        }
        case 'session/itemDetail': {
          assert.deepEqual(Object.keys(params).sort(), [
            'branch_id',
            'item_id',
            'observed_session_id',
            'session_id',
          ]);
          assert.equal(params.observed_session_id, id);
          assert.equal(params.session_id, id);
          assert.equal(params.branch_id, session.selected_branch_id);
          let detail = details.find((item) => item.id === params.item_id);
          const item = items.find((item) => item.id === params.item_id);
          if (!detail && item?.body.kind === 'message' && !item.body.has_detail) {
            const { has_detail: _preview, ...body } = item.body;
            detail = { ...item, body };
          }
          if (!detail && item?.body.kind === 'reasoning') {
            const { finished: _preview, ...body } = item.body;
            detail = { ...item, body };
          }
          assert.ok(detail, `Unexpected detail: ${params.item_id}`);
          return detail;
        }
        default:
          throw new Error(`Unexpected fixture RPC: ${method}`);
      }
    },
    { history: true },
  );
  return {
    sockets,
    session,
    event(event, scopeKind = 'session') {
      for (const [scopeKey, { socket, scope }] of observations)
        if (scope.kind === scopeKind && sockets.has(socket)) notifyChange(socket, scopeKey, event);
    },
  };
}
