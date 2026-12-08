// Real App + isolated Vite; only JSON-RPC is mocked. No external service is contacted.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { waitForApp } from './test-helpers.js';
import { FixtureMetadata } from './test-fixtures/rpc.js';

const session = 'timeline-session',
  branch = 'timeline-branch',
  turnId = 'timeline-turn';
const project = { id: 'timeline-project', directory: '/fixture/timeline', name: 'Timeline', archived: false };
const usage = { input_tokens: 1234, output_tokens: 567, generation_ms: 500 };
const started = '2026-01-01T00:00:00Z';
const stats = (tool_calls, edited_files = 0) => ({ tool_calls, edited_files, coverage: 'complete' });
const state = (running) => ({
  kind: running ? 'running' : 'finished',
  execution: 'conversation',
  parent: null,
  started_at: started,
  ...(running
    ? {}
    : { finished_at: '2026-01-01T00:00:01Z', result: { kind: 'stopped', reason: 'end_turn' } }),
  usage,
  consumed_through: null,
});
const turn = (running, stats) => ({
  id: turnId,
  session_id: session,
  branch_id: branch,
  created_at: started,
  state: state(running),
  has_output: true,
  stats,
});
const message = (id, position, text, source, mode = null) => ({
  id,
  turn_id: turnId,
  position,
  durability: 'confirmed',
  body: {
    kind: 'message',
    source: { kind: source },
    content: [{ kind: 'text', text, truncated: false }],
    submission: mode
      ? {
          original_branch_id: branch,
          original_mode: mode,
          queue_order: String(position),
          created_at: started,
        }
      : null,
    reply_to: null,
    has_detail: false,
  },
});
const tool = (id, position, phase = 'finished') => ({
  id,
  turn_id: turnId,
  position,
  durability: phase === 'finished' ? 'confirmed' : 'temporary',
  body: {
    kind: 'tool',
    call_id: `call-${id}`,
    name: 'read',
    phase,
    description: `fixture ${id}`,
    resource: null,
    waiting_for_agent: false,
  },
});
const reasoning = (id, position) => ({
  id,
  turn_id: turnId,
  position,
  durability: 'confirmed',
  body: { kind: 'reasoning', text: `Reasoning ${id}`, elapsed_seconds: 1, finished: true },
});
const input = message('input', 0, 'Initial user request', 'user', 'followup');
// A private position 2 is deliberately absent; it must not split the first group.
const first = Array.from({ length: 25 }, (_, i) =>
  i < 4 ? tool(i ? `first-tool-${i}` : 'first-tool', i ? i + 2 : 1) : reasoning(`first-thought-${i}`, i + 2),
);
first[0].body.resource = { kind: 'edit', path: '/fixture/one' };
first[1].body.resource = { kind: 'edit', path: '/fixture/two' };
const text = message('answer', 27, 'Visible answer between groups', 'assistant');
const second = Array.from({ length: 12 }, (_, i) =>
  i < 2 ? tool(i ? 'second-tool-1' : 'second-tool', i + 28) : reasoning(`second-thought-${i}`, i + 28),
);
second[0].body.resource = { kind: 'edit', path: '/fixture/three' };
const steer = message('steer', 40, 'User steering boundary', 'user', 'steer');
const third = [tool('live-tool', 41, 'running'), reasoning('live-thought', 42)];
const copyText = `完整助手回复\n${'正文'.repeat(10000)}\n尾部`;
const finalAnswer = message('final-answer', 44, 'Final assistant answer', 'assistant');
const virtualGroup = Array.from({ length: 150 }, (_, i) => tool(`virtual-${i}`, i + 1));
const readingGroup = Array.from({ length: 25 }, (_, i) => tool(`reading-${i}`, i + 28));
const readingAnswer = { ...finalAnswer, position: 53 };
const cursor = (item) => ({ turn_id: turnId, item_id: item.id, position: item.position });
const group = (items, count, calls, edited, active = false) => ({
  kind: 'group',
  start: cursor(items[0]),
  end: cursor(items.at(-1)),
  item_count: count,
  stats: stats(calls, edited),
  active,
  tool_preview: active
    ? { name: items[0].body.name, description: items[0].body.description, phase: 'running' }
    : null,
  failed: false,
});
const itemRow = (item) => ({ kind: 'item', item });
const groups = (running) => [
  group(first, 25, 4, 2),
  group(second, 12, 2, 1),
  group(third, third.length, third.filter((item) => item.body.kind === 'tool').length, 0, running),
];
const rows = (running) => [
  itemRow(input),
  groups(running)[0],
  itemRow(text),
  groups(running)[1],
  itemRow(steer),
  groups(running)[2],
  ...(running ? [] : [itemRow(finalAnswer)]),
];
const range = (_id, start, end) => ({
  session_id: session,
  turn_id: turnId,
  start,
  end,
  before: null,
  after: null,
});

function snapshot(scope, running, turnStats) {
  const view = {
    id: session,
    project_id: project.id,
    workspace_id: project.id,
    parent_id: null,
    root_id: session,
    selected_branch_id: branch,
    name: 'root',
    title: 'Timeline fixture',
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
    projects: [project],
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
                : { kind: 'fixed', cursor: { kind: 'end_of_turn', turn_id: turnId } },
            },
          ]
        : [],

    history:
      scope.kind === 'session'
        ? {
            range: {
              branch_id: branch,
              visible_cursor: { kind: 'end_of_turn', turn_id: turnId },
              visible_ends: [{ kind: 'end_of_turn', turn_id: turnId }],
              messages_complete: true,
              turn_ids: [turnId],
              before: null,
              after: null,
            },
            turns: [turn(running, turnStats)],
            items: running ? [input] : [input, finalAnswer],
          }
        : null,
  };
}

async function fixture(page, running, scenario = '') {
  third.splice(2);
  third[0] = tool('live-tool', 41, running ? 'running' : 'finished');
  const calls = [],
    subscriptions = new Map();
  let socket,
    serial = 0,
    merged = false,
    prefixSelected = false,
    failNext = false,
    copyResponse;
  let copyCount = 0;
  let currentStats = scenario === 'plain' ? stats(0) : stats(running ? 6 : 7, 3);
  const delayedMembers = new Map();
  const historyFailures = new Map();
  const direct = {
    ...message('live-text', 44, '[Selectable direct text](https://example.org)', 'assistant'),
    durability: 'temporary',
  };
  let streamPreview = {
    ...text,
    durability: 'temporary',
    body: { ...text.body, has_detail: true, content: [{ ...text.body.content[0], truncated: true }] },
  };
  let detailText = `${text.body.content[0].text}, updated preview, with direct detail`;
  let deliverDetail;
  const collaboratorId = 'timeline-collaborator';
  const collaboratorSource = {
    kind: 'agent',
    source: { kind: 'turn', target: { session_id: collaboratorId, turn_id: 'collaborator-turn' } },
  };
  const collaboratorInput = (item) => ({ ...item, body: { ...item.body, source: collaboratorSource } });
  const received = collaboratorInput(message('received', 0, 'Received Agent input', 'agent', 'followup'));
  const pending = {
    ...collaboratorInput(message('queued', 0, 'Queued Agent input', 'agent', 'followup')),
    turn_id: 'pending-turn',
  };
  const currentRows = () => {
    if (scenario === 'stream-body')
      return rows(running).map((row) => (row.item?.id === text.id ? itemRow(streamPreview) : row));
    if (prefixSelected) return [itemRow(input)];
    if (scenario === 'plain') return [itemRow(input), itemRow(finalAnswer)];
    if (scenario === 'virtual-tail') return [itemRow(input), group(virtualGroup, 150, 150, 0)];
    if (scenario === 'group-reading')
      return [
        itemRow(input),
        groups(false)[0],
        itemRow(text),
        group(readingGroup, 25, 25, 0),
        itemRow(readingAnswer),
      ];
    if (scenario === 'atomic')
      return running
        ? [itemRow(input), groups(true)[2]]
        : [itemRow(input), group(third, third.length, 1, 0, false), itemRow(finalAnswer)];
    if (scenario === 'merge' && merged)
      return [itemRow(input), group([...first, ...second], 37, 6, 3), itemRow(steer), groups(running)[2]];
    if (scenario === 'direct')
      return [
        ...rows(running).filter((row) => row.kind !== 'item' || row.item.id !== 'final-answer'),
        itemRow(running ? direct : { ...direct, durability: 'confirmed' }),
      ];
    return rows(running);
  };
  const histories = new Map();
  const metadata = new FixtureMetadata();
  const seedFixture = (value) => {
    if (value.history) histories.set(value.history.range.branch_id, value.history);
    metadata.seed(value);
  };
  const initial = snapshot({ kind: 'session', session_id: session }, running, currentStats);
  if (scenario === 'group-reading') initial.history.items = [input, readingAnswer];
  if (scenario === 'virtual-tail') initial.history.items = [input];
  if (scenario === 'collaborator-inputs') {
    const root = initial.sessions[0];
    root.queued = 1;
    initial.sessions.push({
      ...root,
      id: collaboratorId,
      name: 'Collaborator',
      parent_id: session,
      selected_branch_id: 'collaborator-branch',
      queued: 0,
    });
    initial.history.items = [received, finalAnswer];
  }
  if (scenario === 'stream-body' && running) initial.history.items = [input, streamPreview];
  if (scenario === 'history-target') initial.history.range.before = turnId;
  if (scenario.startsWith('turn-copy')) {
    initial.history.items = [input];
    initial.history.range.messages_complete = false;
    if (scenario === 'turn-copy') initial.history.range.copy_items = { [turnId]: text.id };
  }
  seedFixture(initial);
  const send = (packet) => socket.send(JSON.stringify({ jsonrpc: '2.0', ...packet }));
  const notify = (method, params) => send({ method, params });
  await page.routeWebSocket('**/rpc', (route) => {
    socket = route;
    route.onMessage((raw) => {
      for (const call of Array.isArray(JSON.parse(String(raw)))
        ? JSON.parse(String(raw))
        : [JSON.parse(String(raw))]) {
        calls.push(call);
        const { method, params = {}, id } = call;
        let result = null;
        if (method === 'initialize')
          result = { protocol_version: params.protocol_version, instance_id: 'timeline-fixture' };
        else if (method === 'subscription/subscribe') {
          subscriptions.set(JSON.stringify(params.scope), params.scope);
        } else if (method === 'subscription/unsubscribe') {
          subscriptions.delete(JSON.stringify(params.scope));
        } else if (
          [
            'project/list',
            'project/read',
            'project/sessions',
            'session/read',
            'session/collaboration',
            'session/branches',
          ].includes(method)
        ) {
          result = metadata.read(method, params);
        } else if (method === 'session/history' && params.position.kind === 'anchor') {
          assert.equal(params.limit, 1);
          assert.equal(params.position.turn_id, turnId);
          const page = histories.get(params.branch_id);
          assert.ok(page, `missing history for ${params.branch_id}`);
          result = {
            ...page,
            turns: [{ ...turn(running, currentStats), branch_id: params.branch_id }],
            range: {
              ...page.range,
              visible_ends: [running ? null : { kind: 'end_of_turn', turn_id: turnId }],
              copy_items: !running ? { [turnId]: finalAnswer.id } : {},
            },
          };
        } else if (method === 'session/history' && params.position.kind === 'latest') {
          result = histories.get(params.branch_id);
          assert.ok(result, `missing history for ${params.branch_id}`);
        } else if (method === 'session/history' && scenario === 'history-target') {
          historyFailures.set(params.branch_id, (message) =>
            send({ id, error: { code: -32000, message, data: { kind: 'Conflict' } } }),
          );
          continue;
        } else if (method === 'session/itemOverviews') {
          assert.deepEqual(Object.keys(params).sort(), [
            'branch_id',
            'item_ids',
            'observed_session_id',
            'session_id',
            'turn_id',
          ]);
          assert.equal(params.observed_session_id, session);
          assert.equal(params.session_id, session);
          assert.equal(params.turn_id, turnId);
          assert.equal(params.branch_id, prefixSelected ? 'fork' : branch);
          assert.ok(params.item_ids.length && params.item_ids.length <= 32);
          const visible = prefixSelected
            ? [input]
            : [
                ...currentRows()
                  .filter((row) => row.kind === 'item')
                  .map((row) => row.item),
                ...first,
                ...second,
                ...third,
                ...virtualGroup,
                ...readingGroup,
              ];
          result = visible.filter((item) => params.item_ids.includes(item.id));
        } else if (method === 'session/itemDetail' && scenario === 'stream-body') {
          assert.equal(params.item_id, text.id);
          const detail = message(text.id, text.position, detailText, 'assistant');
          const { has_detail: _hasDetail, ...body } = detail.body;
          const response = { ...detail, durability: streamPreview.durability, body };
          if (!deliverDetail) {
            deliverDetail = () => send({ id, result: response });
            continue;
          }
          result = response;
        } else if (method === 'session/itemDetail' && scenario === 'turn-copy') {
          assert.equal(params.item_id, text.id);
          const attempt = ++copyCount;
          const detail = message(
            text.id,
            text.position,
            attempt === 1 ? copyText : 'Stale clipboard text',
            'assistant',
          );
          const { has_detail: _hasDetail, ...body } = detail.body;
          if (attempt === 1) result = { ...detail, body };
          else {
            copyResponse = () => send({ id, result: { ...detail, body } });
            continue;
          }
        } else if (method === 'session/queue') {
          const pendingTurn = {
            ...turn(false, stats(0)),
            id: pending.turn_id,
            state: { kind: 'pending', first_item: pending.id },
            has_output: false,
          };
          result = {
            branch_id: params.branch_id,
            after: params.after ?? null,
            turns: scenario === 'collaborator-inputs' ? [pendingTurn] : [],
            items: scenario === 'collaborator-inputs' ? [pending] : [],
            next: null,
          };
        } else if (method === 'session/timeline') {
          if (failNext && params.position.kind === 'latest') {
            failNext = false;
            send({
              id,
              error: { code: -32000, message: 'Injected latest failure', data: { kind: 'Conflict' } },
            });
            continue;
          } else {
            const partial = scenario === 'partial';
            const anchored = scenario === 'refresh-failure';
            const selected = anchored ? currentRows().slice(3) : currentRows();
            const page = {
              range: {
                ...range(
                  `timeline-${++serial}`,
                  anchored ? 28 : 0,
                  partial ? 28 : scenario === 'virtual-tail' ? 151 : scenario === 'group-reading' ? 54 : 45,
                ),
                before: anchored ? cursor(text) : null,
                after: partial ? cursor(text) : null,
              },
              rows: partial ? [itemRow(input), groups(false)[0], itemRow(text)] : selected,
            };
            result = page;
          }
        } else if (method === 'session/groupItems') {
          const all = [
            first,
            second,
            third,
            virtualGroup,
            readingGroup,
            ...(merged ? [[...first, ...second]] : []),
          ];
          const items = all.find(
            (set) => set[0].id === params.group.start.item_id && set.at(-1).id === params.group.end.item_id,
          );
          assert.ok(items, `unexpected group ${JSON.stringify(params.group)}`);
          const current = group(items, 0, 0, 0);
          assert.deepEqual(
            params.group,
            { start: current.start, end: current.end },
            'read uses the exact directory group boundaries',
          );
          const paging = scenario === 'group-tail' || scenario === 'group-stale';
          const position = params.position.kind;
          const tail = items.slice(5);
          const end = position === 'latest' ? items.length : params.position.cursor.position - 1;
          const start = Math.max(0, end - 50);
          const virtual = scenario === 'virtual-tail';
          const selected = virtual
            ? items.slice(start, end)
            : !paging
              ? items
              : position === 'before'
                ? items.slice(0, 5)
                : tail;
          const page = {
            range: {
              ...range(`group-${++serial}`, selected[0].position, selected.at(-1).position + 1),
              before:
                (virtual && start > 0) || (paging && position === 'latest') ? cursor(selected[0]) : null,
              after: position === 'before' && (paging || virtual) ? params.position.cursor : null,
            },
            items: selected,
          };
          if (paging || (virtual && position === 'before')) {
            delayedMembers.set(position, () => send({ id, result: page }));
            continue;
          }
          result = page;
        } else if (method === 'model/list') result = { current: 'fixture/model', choices: [] };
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
  const event = (change) => {
    for (const scope of subscriptions.values())
      if (scope.kind === 'session' && scope.session_id === session) notify('event', { scope, event: change });
  };
  return {
    calls,
    invalidateCopy() {
      event({ kind: 'items_changed', session_id: session, turn_id: turnId, item_ids: [text.id] });
    },
    streamPreview() {
      const part = streamPreview.body.content[0];
      const text = `${part.text}, updated preview`;
      streamPreview = { ...streamPreview, body: { ...streamPreview.body, content: [{ ...part, text }] } };
      event({ kind: 'items_changed', session_id: session, turn_id: turnId, item_ids: [streamPreview.id] });
      return text;
    },
    deliverStreamDetail() {
      assert.ok(deliverDetail, 'assistant has a pending detail read');
      deliverDetail();
      return detailText;
    },
    appendStreamDetail() {
      const suffix = ', then appended content';
      detailText += suffix;
      event({
        kind: 'items_changed',
        session_id: session,
        turn_id: turnId,
        item_ids: [text.id],
      });
      return detailText;
    },
    deliverCopy() {
      assert.ok(copyResponse, 'a copy read is pending');
      copyResponse();
    },
    deliverMembers(position) {
      const deliver = delayedMembers.get(position);
      assert.ok(deliver, `pending member page: ${position}`);
      delayedMembers.delete(position);
      deliver();
    },
    confirmLiveTool() {
      third[0] = tool('live-tool', 41, 'finished');
      event({ kind: 'items_changed', session_id: session, turn_id: turnId, item_ids: [third[0].id] });
      currentStats = { ...stats(7, null), coverage: 'loaded' };
      event({ kind: 'turn_changed', session_id: session, turn_id: turnId });
    },
    failRefresh() {
      failNext = true;
    },
    merge() {
      merged = true;
      event({ kind: 'items_removed', session_id: session, turn_id: turnId, item_ids: ['answer'] });
      event({ kind: 'timeline_changed', session_id: session, turn_id: turnId });
    },
    finishAtomic() {
      running = false;
      currentStats = stats(7, 3);
      const changes = [
        { kind: 'items_changed', session_id: session, turn_id: turnId, item_ids: [finalAnswer.id] },
        { kind: 'turn_changed', session_id: session, turn_id: turnId },
        { kind: 'timeline_changed', session_id: session, turn_id: turnId },
      ];
      for (const scope of subscriptions.values())
        if (scope.kind === 'session' && scope.session_id === session)
          socket.send(
            JSON.stringify(
              changes.map((change) => ({
                jsonrpc: '2.0',
                method: 'event',
                params: { scope, event: change },
              })),
            ),
          );
    },
    finishDirect() {
      running = false;
      currentStats = stats(7, 3);
      event({ kind: 'turn_changed', session_id: session, turn_id: turnId });
      event({ kind: 'timeline_changed', session_id: session, turn_id: turnId });
    },
    failHistory(branchId, message) {
      assert.ok(historyFailures.has(branchId), `pending history page: ${branchId}`);
      historyFailures.get(branchId)(message);
      historyFailures.delete(branchId);
    },
    switchHistory(branchId) {
      const scope = { kind: 'session', session_id: session };
      const next = snapshot(scope, false, stats(0));
      next.sessions[0].selected_branch_id = branchId;
      next.branches[0].id = branchId;
      Object.assign(next.history.range, { branch_id: branchId, before: turnId });
      seedFixture(next);
      event({ kind: 'session_changed', session_id: session });
      event({ kind: 'branches_changed', session_id: session });
    },
    switchPrefix() {
      prefixSelected = true;
      const scope = { kind: 'session', session_id: session };
      const next = snapshot(scope, false, stats(0));
      const end = { kind: 'through_item', turn_id: turnId, item_id: input.id };
      next.sessions[0].selected_branch_id = 'fork';
      next.branches = [{ id: 'fork', session_id: session, fork: end, head: { kind: 'fixed', cursor: end } }];
      next.history.items = [input];
      Object.assign(next.history.range, {
        branch_id: 'fork',
        visible_cursor: end,
        visible_ends: [end],
      });
      seedFixture(next);
      event({ kind: 'session_changed', session_id: session });
      event({ kind: 'branches_changed', session_id: session });
    },
    grow() {
      third.push(tool('live-added', 43, 'running'));
      event({ kind: 'timeline_changed', session_id: session, turn_id: turnId });
    },
    finish() {
      running = false;
      currentStats = stats(7, 3);
      third[0] = tool('live-tool', 41, 'finished');
      third[2] = tool('live-added', 43, 'finished');
      for (const item of [third[0], third[2]])
        event({ kind: 'items_changed', session_id: session, turn_id: turnId, item_ids: [item.id] });
      event({ kind: 'turn_changed', session_id: session, turn_id: turnId });
      event({ kind: 'timeline_changed', session_id: session, turn_id: turnId });
    },
  };
}

async function expectMemberRead(requests, position) {
  for (let frame = 0; frame < 120; frame++) {
    if (requests().at(-1)?.params.position.kind === position) return;
    await new Promise((resolve) => setTimeout(resolve, 16));
  }
  assert.fail(`expected process members ${position}`);
}

async function waitForGroupSlide(group) {
  await group.evaluate(async (node) => {
    const animations = node.querySelector('.process-frame').getAnimations();
    await Promise.all(animations.map((animation) => animation.finished));
  });
}

async function checkProcessHeight(viewport) {
  const sizes = await viewport.evaluate((node) => {
    const style = getComputedStyle(node);
    return {
      screen: 0.54 * window.innerHeight,
      cap: Number.parseFloat(style.maxHeight),
      height: node.getBoundingClientRect().height,
      overflows: node.scrollHeight > node.clientHeight,
    };
  });
  const expected = sizes.screen;
  assert.ok(Math.abs(sizes.cap - expected) < 1, `computed process cap: ${JSON.stringify(sizes)}`);
  assert.ok(Math.abs(sizes.height - expected) < 1 && sizes.overflows, 'the long group scrolls at its cap');
  return sizes;
}

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  {
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
    await fixture(page, false, 'collaborator-inputs');
    await page.goto(`${server.resolvedUrls.local[0]}sessions/${session}`, { waitUntil: 'commit' });
    const queued = page.locator('[data-pending-entry="queued"]');
    const received = page.locator('[data-turn="timeline-turn"] [data-item="received"]');
    await queued.getByText('Queued Agent input', { exact: true }).waitFor();
    await received.getByText('Received Agent input').waitFor();
    for (const input of [queued, received]) {
      const source = input.getByRole('link', { name: 'Collaborator', exact: true });
      assert.equal(await source.getAttribute('href'), '/sessions/timeline-collaborator');
    }
    const overview = page.getByRole('region', { name: '协作成员' });
    await overview
      .getByRole('button', { name: /Collaborator/ })
      .first()
      .waitFor();
    assert.equal(await page.getByRole('region', { name: '协作消息' }).count(), 0);
    await page.close();
    console.log('Collaborator inputs render in the queue and transcript without sidebar history');
  }
  const screenshots = '/tmp/ash-timeline-review';
  await mkdir(screenshots, { recursive: true });
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark']) {
      // Separate contexts make finished, collapsed and running behavior independent.
      for (const running of [false, true]) {
        const context = await browser.newContext({
          viewport: { width, height: width === 375 ? 812 : 960 },
          colorScheme,
        });
        const page = await context.newPage();
        page.setDefaultTimeout(15000);
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.stack || error.message));
        const streamBody = running && width === 1440 && colorScheme === 'light';
        const mock = await fixture(page, running, streamBody ? 'stream-body' : '');
        try {
          await page.goto(`${server.resolvedUrls.local[0]}sessions/${session}`, { waitUntil: 'commit' });
          await waitForApp(page);
          await page.evaluate((theme) => {
            document.documentElement.dataset.theme = theme;
            window.dispatchEvent(new Event('ash-theme-change'));
          }, colorScheme);
          const entry = page.locator(`[data-turn="${turnId}"]`).first();
          const timelineCalls = () => mock.calls.filter((call) => call.method === 'session/timeline');
          const groupCalls = () => mock.calls.filter((call) => call.method === 'session/groupItems');
          const detailCalls = () => mock.calls.filter((call) => call.method === 'session/itemDetail');
          const headings = entry.locator('[data-process-group] > button');
          if (!running) {
            await entry.getByText('Initial user request', { exact: true }).waitFor();
            await entry.getByText('Final assistant answer', { exact: true }).waitFor();
            const outer = entry.getByRole('button', { name: '展开执行过程', exact: true });
            await outer.waitFor();
            const count = entry.locator('.message-status').getByText('7 次工具调用', { exact: true });
            await count.waitFor();
            assert.match(await outer.innerText(), /编辑 3 个文件/);
            assert.equal(await outer.locator('svg').getAttribute('aria-hidden'), 'true');
            assert.equal(
              await outer.locator('svg').evaluate((node) => getComputedStyle(node).transform),
              'none',
            );
            assert.equal(timelineCalls().length, 0, 'folded Turn does not load its directory');
            assert.equal(groupCalls().length, 0, 'folded Turn does not load members');
            assert.equal(detailCalls().length, 0, 'folded Turn does not load private details');
            assert.equal(await headings.count(), 0, 'folded Turn has no group headers');
            await outer.press('Enter');
          }
          await entry.getByText('Visible answer between groups', { exact: true }).waitFor();
          await entry
            .locator('[data-item="steer"]')
            .getByText('User steering boundary', { exact: false })
            .waitFor();
          await page.waitForFunction(
            () => document.querySelectorAll('[data-turn="timeline-turn"] [data-process-group]').length === 3,
          );
          assert.ok(timelineCalls().length > 0, 'opening the Turn requests its directory');
          const outerStatus = entry.locator('.message-status').first();
          assert.equal(await outerStatus.getAttribute('aria-expanded'), 'true');
          assert.match(
            await outerStatus.innerText(),
            running ? /Working.*6 次工具调用/s : /Worked.*7 次工具调用/s,
          );
          assert.equal(await outerStatus.getByRole('timer').count(), 1);
          const chevron = await outerStatus.evaluate(async (node) => {
            const icon = node.querySelector('svg');
            await Promise.all(icon.getAnimations().map((animation) => animation.finished));
            return {
              trailing: node.lastElementChild?.lastElementChild === icon,
              rotated: getComputedStyle(icon).transform !== 'none',
              width: icon.getBoundingClientRect().width,
              overflows: node.scrollWidth > node.clientWidth,
            };
          });
          assert.ok(chevron.trailing && chevron.rotated && chevron.width <= 16 && !chevron.overflows);
          assert.doesNotMatch(
            await outerStatus.innerText(),
            /执行过程|\bin\b|\bout\b|1.2k|567/,
            'the status does not add tokens or a repeated process title',
          );
          for (const heading of await headings.all()) {
            assert.equal(await heading.getAttribute('aria-expanded'), 'false');
            assert.doesNotMatch(
              await heading.innerText(),
              /执行过程|0 个文件/,
              'group summaries omit repeated labels and zero counts',
            );
            const shape = await heading.evaluate((node) => ({
              border: getComputedStyle(node).borderBottomWidth,
              width: node.getBoundingClientRect().width,
              parent: node.parentElement.getBoundingClientRect().width,
            }));
            assert.equal(shape.border, '0px', 'a compact group is not a second bordered status bar');
            assert.ok(
              shape.width < shape.parent,
              'the disclosure stays next to its text instead of spanning the row',
            );
          }
          if (!running) {
            const mixedRows = await entry.evaluate(async (node) => {
              // Check resting geometry; the slide test covers the intermediate layout.
              const disclosure = node.querySelector('[class*="_disclosure_"]');
              await Promise.all(disclosure.getAnimations().map((animation) => animation.finished));
              const groups = [...node.querySelectorAll('[data-process-group] > button')];
              const step = (id) => node.querySelector(`[data-item="${id}"]`).closest('.conversation-step');
              const rows = [
                node.querySelector('.message-status'),
                groups[0],
                step('answer'),
                groups[1],
                step('steer'),
                groups[2],
                step('final-answer'),
              ].map((item) => item.getBoundingClientRect());
              return {
                row: Number.parseFloat(getComputedStyle(groups[0]).minHeight),
                gap: Number.parseFloat(getComputedStyle(node.querySelector('.assistant-message')).rowGap),
                heights: rows.map(({ height }) => height),
                gaps: rows.slice(1).map((item, index) => item.top - rows[index].bottom),
              };
            });
            assert.ok(
              mixedRows.gaps.every((gap) => Math.abs(gap - mixedRows.gap) <= 0.5),
              `mixed directory spacing: ${JSON.stringify(mixedRows)}`,
            );
            assert.ok(
              mixedRows.heights.every(
                (height, index) => index === 4 || Math.abs(height - mixedRows.row) <= 0.5,
              ),
              `mixed compact rows: ${JSON.stringify(mixedRows)}`,
            );
            assert.equal(groupCalls().length, 0, 'folded groups do not load members');
            assert.equal(detailCalls().length, 0, 'folded groups do not load private detail');
            const order = await entry.evaluate((node) =>
              [...node.querySelectorAll('[data-process-group], [data-item]')].map((el) =>
                el.hasAttribute('data-process-group') ? 'group' : el.getAttribute('data-item'),
              ),
            );
            assert.deepEqual(
              order,
              ['input', 'group', 'answer', 'group', 'steer', 'group', 'final-answer'],
              'Text and Steer split separate process groups',
            );
            assert.match(
              await headings.nth(0).innerText(),
              /4 次工具调用/,
              'summary comes from directory stats before members are loaded',
            );
            assert.match(await headings.nth(1).innerText(), /2 次工具调用/);
            await entry.getByRole('button', { name: '展开过程分组', exact: true }).first().click();
            const viewport = entry.locator('.process-window');
            await entry.locator('[data-process-group]').first().locator('[data-item="first-tool"]').waitFor();
            await waitForGroupSlide(entry.locator('[data-process-group]').first());
            const portrait = await checkProcessHeight(viewport);
            if (width === 375 && colorScheme === 'light') {
              await page.setViewportSize({ width: 812, height: 375 });
              const landscape = await checkProcessHeight(viewport);
              assert.ok(landscape.height < portrait.height, 'shorter viewport lowers the cap');
              console.log('process viewport height', { portrait, landscape });
              await page.setViewportSize({ width, height: 812 });
            }
            assert.ok(groupCalls().length > 0, 'opening a group loads its members');
            assert.ok(
              groupCalls().every((call) => call.params.group.start.item_id === 'first-tool'),
              'only the chosen group is read',
            );
            assert.equal(detailCalls().length, 0, 'group overview does not fetch tool detail');
            assert.match(
              await headings.nth(0).innerText(),
              /4 次工具调用/,
              'summary does not shrink to the loaded subset',
            );
          } else {
            assert.equal(groupCalls().length, 0, 'running groups do not prefetch members');
            await headings.nth(2).click();
            const live = entry.locator('[data-item="live-tool"]');
            await live.waitFor();
            if (width === 375 && colorScheme === 'light') {
              const reads = () => [timelineCalls().length, groupCalls().length, detailCalls().length];
              const beforeStats = reads();
              await outerStatus.focus();
              const status = await outerStatus.elementHandle();
              mock.confirmLiveTool();
              await outerStatus.getByText('编辑文件数未知', { exact: true }).waitFor();
              const loaded = outerStatus.getByText('已加载', { exact: true });
              await loaded.waitFor();
              assert.ok(
                await loaded.evaluate((label) => {
                  const icon = label.nextElementSibling;
                  if (!icon?.matches('svg')) return false;
                  const text = label.getBoundingClientRect();
                  const arrow = icon.getBoundingClientRect();
                  return arrow.top < text.bottom && arrow.bottom > text.top;
                }),
                'on narrow screens the chevron stays with the last label',
              );
              assert.match(await outerStatus.getAttribute('aria-description'), /7 次工具调用.*已加载/);
              assert.ok(await status.evaluate((node) => node.isConnected && node === document.activeElement));
              assert.deepEqual(reads(), beforeStats, 'stat updates do not refetch process content');
              assert.ok(!mock.calls.some((call) => call.method.startsWith('session/debug')));
            }
            const identity = await live.elementHandle();
            assert.ok(identity);
            await live.evaluate((node) => {
              const button = node.querySelector('button');
              if (!button) throw new Error('live item requires a focusable control');
              button.focus();
              const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
              let text;
              while ((text = walker.nextNode()) && !text.textContent.trim()) {}
              if (!text) throw new Error('live item requires selectable text');
              const selection = getSelection();
              selection.setBaseAndExtent(text, 0, text, Math.min(3, text.length));
              const saved = {
                node,
                button,
                anchor: selection.anchorNode,
                focus: selection.focusNode,
                start: selection.anchorOffset,
                end: selection.focusOffset,
                text: selection.toString(),
                removed: false,
              };
              saved.observer = new MutationObserver((records) => {
                for (const record of records)
                  for (const removed of record.removedNodes)
                    if ((removed === node || removed.contains(node)) && !node.isConnected)
                      saved.removed = true;
              });
              saved.observer.observe(document.querySelector('.conversation'), {
                subtree: true,
                childList: true,
              });
              window.__timelineIdentity = saved;
            });
            const check = async (label) => {
              const actual = await page.evaluate(() => {
                const s = window.__timelineIdentity,
                  selection = getSelection();
                return {
                  connected: s.node.isConnected,
                  removed: s.removed,
                  focus: document.activeElement === s.button,
                  selection: selection.toString(),
                  expected: s.text,
                  anchor: selection.anchorNode === s.anchor,
                  focusNode: selection.focusNode === s.focus,
                  start: selection.anchorOffset === s.start,
                  end: selection.focusOffset === s.end,
                };
              });
              assert.ok(actual.expected, 'fixture selection is nonempty');
              assert.deepEqual(
                actual,
                {
                  connected: true,
                  removed: false,
                  focus: true,
                  selection: actual.expected,
                  expected: actual.expected,
                  anchor: true,
                  focusNode: true,
                  start: true,
                  end: true,
                },
                label,
              );
            };
            const takeComputations = () => page.evaluate(() => window.__timelineComputations());
            if (streamBody) {
              const assistant = entry.locator('[data-item="answer"]');
              await assistant.getByText('Visible answer between groups', { exact: true }).waitFor();
              await page.evaluate(async () => {
                const url = performance
                  .getEntriesByType('resource')
                  .find((entry) => new URL(entry.name).pathname === '/src/store.ts').name;
                const { facts } = await import(url);
                const content = facts.content('timeline-session');
                let counts = { timelineRows: 0, visibleItemsFor: 0 };
                for (const name of Object.keys(counts)) {
                  const method = content[name].bind(content);
                  content[name] = (...args) => {
                    counts[name]++;
                    return method(...args);
                  };
                }
                window.__timelineComputations = () => {
                  const result = counts;
                  counts = { timelineRows: 0, visibleItemsFor: 0 };
                  return result;
                };
              });
              const reads = () => [timelineCalls().length, groupCalls().length, detailCalls().length];
              const before = reads();
              assert.equal(before[2], 1, 'assistant requests one direct detail');
              await assistant.getByText(mock.streamPreview(), { exact: true }).waitFor();
              const preview = await takeComputations();
              assert.deepEqual(
                reads(),
                before,
                'a preview hint keeps the in-flight detail request coalesced',
              );
              await check('assistant preview preserves protected Item DOM, selection, and focus');

              await assistant.getByText(mock.deliverStreamDetail(), { exact: true }).waitFor();
              for (let frame = 0; detailCalls().length < before[2] + 1 && frame < 120; frame++)
                await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
              assert.equal(
                detailCalls().length,
                before[2] + 1,
                'invalidation replays after the held detail read',
              );
              await takeComputations(); // Exclude the first direct detail install from the change measurement.
              await assistant.getByText(mock.appendStreamDetail(), { exact: true }).waitFor();
              const append = await takeComputations();
              assert.deepEqual(
                reads(),
                [before[0], before[1], before[2] + 2],
                'each invalidation eventually re-reads detail without refetching directory or groups',
              );
              await check('assistant detail append preserves protected Item DOM, selection, and focus');
              const unchanged = { timelineRows: 0, visibleItemsFor: 0 };
              assert.deepEqual(
                { preview, append },
                { preview: unchanged, append: unchanged },
                'body-only packets do not recompute directory rows or visible membership',
              );
            }
            const before = timelineCalls().length;
            mock.grow();
            await page.waitForFunction(() => document.querySelector('[data-item="live-added"]'));
            assert.ok(timelineCalls().length > before, 'directory is re-read after its change notification');
            await entry.locator('[data-item="live-added"]').waitFor();
            await check('live group growth preserves Item DOM, selection, and focus');
            if (streamBody) {
              const growth = await takeComputations();
              assert.ok(growth.timelineRows && growth.visibleItemsFor, 'topology growth exercises the probe');
            }
            mock.finish();
            await page.waitForFunction(
              () =>
                document.querySelector('[data-turn="timeline-turn"]')?.getAttribute('aria-busy') === 'false',
            );
            await check('completion preserves protected Item DOM, selection, and focus');
            await page.evaluate(() => window.__timelineIdentity.observer.disconnect());
          }
          await page.screenshot({
            path: `${screenshots}/${width}-${colorScheme}-${running ? 'running' : 'finished'}.png`,
            fullPage: true,
          });
          assert.deepEqual(errors, [], 'no uncaught browser errors');
        } catch (error) {
          await page
            .screenshot({
              path: `${screenshots}/${width}-${colorScheme}-${running ? 'running' : 'finished'}-failure.png`,
              fullPage: true,
            })
            .catch(() => {});
          console.error(
            'Timeline failure',
            JSON.stringify({
              width,
              colorScheme,
              running,
              errors,
              calls: mock.calls.map(({ method, params }) => ({ method, params })),
            }),
          );
          console.error(
            'Turn DOM',
            await page
              .locator(`[data-turn="${turnId}"]`)
              .first()
              .evaluate((node) => node.outerHTML)
              .catch(() => 'missing'),
          );
          throw error;
        } finally {
          await context.close();
        }
      }
    }
  for (const scenario of [
    'partial',
    'group-tail',
    'group-stale',
    'group-reading',
    'virtual-tail',
    'merge',
    'direct',
    'atomic',
    'plain',
    'refresh-failure',
    'completion-failure',
    'branch-prefix',
    'history-target',
    'turn-copy',
    'turn-copy-blank',
  ]) {
    const context = await browser.newContext({
      viewport: { width: 1440, height: 960 },
      colorScheme: 'light',
    });
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.stack || error.message));
    const mock = await fixture(
      page,
      ![
        'partial',
        'plain',
        'group-tail',
        'group-stale',
        'group-reading',
        'virtual-tail',
        'history-target',
        'turn-copy',
        'turn-copy-blank',
      ].includes(scenario),
      scenario,
    );
    try {
      if (scenario === 'refresh-failure' || scenario === 'completion-failure') {
        // Isolate refresh recovery from automatic boundary paging; all requests still use real readers.
        await page.addInitScript(() => {
          const Original = window.IntersectionObserver;
          window.IntersectionObserver = class extends Original {
            observe(target) {
              if (!target.className.includes('itemBoundary')) super.observe(target);
            }
          };
        });
      }
      if (scenario === 'turn-copy') {
        await page.addInitScript(() => {
          Object.defineProperty(navigator, 'clipboard', {
            value: {
              writeText: (text) => {
                window.copiedTurnText = text;
              },
            },
          });
        });
      }
      await page.goto(`${server.resolvedUrls.local[0]}sessions/${session}`, { waitUntil: 'commit' });
      await waitForApp(page);
      const entry = page.locator(`[data-turn="${turnId}"]`).first();
      if (scenario.startsWith('turn-copy')) {
        const status = entry.getByRole('button', { name: '展开执行过程', exact: true });
        await status.waitFor();
        const copy = entry.locator('.message-actions').getByRole('button', { name: '复制', exact: true });
        const details = () => mock.calls.filter(({ method }) => method === 'session/itemDetail');
        const processReads = () =>
          mock.calls.filter(({ method }) => ['session/timeline', 'session/groupItems'].includes(method));
        assert.equal(details().length, 0);
        assert.equal(processReads().length, 0);
        if (scenario === 'turn-copy') {
          await status.hover();
          await copy.click({ timeout: 3000 });
          await page.waitForFunction((full) => window.copiedTurnText === full, copyText);
          assert.equal(details().length, 1);
          assert.equal(processReads().length, 0);
          assert.equal(await entry.locator(`[data-item="${text.id}"]`).count(), 0);
          mock.invalidateCopy();
          await copy.press('Enter');
          for (let frame = 0; details().length < 2 && frame < 120; frame++)
            await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
          assert.equal(details().length, 2);
          mock.switchPrefix();
          await copy.waitFor({ state: 'detached' });
          mock.deliverCopy();
          await page.evaluate(
            () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
          );
          assert.equal(await page.evaluate(() => window.copiedTurnText), copyText);
        } else {
          assert.equal(await copy.count(), 0);
        }
      } else if (scenario === 'history-target') {
        const transcript = page.locator('#conversation');
        const waitRead = async (branchId) => {
          for (let attempt = 0; attempt < 100; attempt++) {
            if (
              mock.calls.some(
                ({ method, params }) =>
                  method === 'session/history' &&
                  params.branch_id === branchId &&
                  params.position.kind === 'before',
              )
            )
              return;
            await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
          }
          assert.fail(`no automatic history read for ${branchId}`);
        };
        await waitRead(branch);
        mock.failHistory(branch, 'Old branch history failed');
        await transcript.getByRole('alert').getByText('Old branch history failed').waitFor();
        mock.switchHistory('history-b');
        await transcript.getByText('Old branch history failed').waitFor({ state: 'hidden', timeout: 3000 });
        await waitRead('history-b');
        mock.switchHistory('history-c');
        await waitRead('history-c');
        mock.failHistory('history-b', 'Obsolete history failure');
        await page.evaluate(
          () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
        );
        assert.equal(await transcript.getByText('Obsolete history failure').count(), 0);
        await transcript.getByText('正在加载…', { exact: true }).waitFor();
        mock.failHistory('history-c', 'Current history failure');
        await transcript.getByRole('alert').getByText('Current history failure').waitFor();
      } else if (scenario === 'branch-prefix') {
        await entry.getByRole('button', { name: '展开过程分组', exact: true }).last().click();
        await entry.locator('[data-item="live-tool"]').waitFor();
        mock.switchPrefix();
        await entry.locator('[data-item="live-tool"]').waitFor({ state: 'detached' });
        await page.evaluate(
          () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
        );
        await entry.getByText('Initial user request', { exact: true }).waitFor();
        assert.deepEqual(
          errors,
          [],
          'switching to an Item prefix disposes hidden Item owners without dereferencing missing facts',
        );
      } else if (scenario === 'refresh-failure' || scenario === 'completion-failure') {
        await entry.getByRole('button', { name: '展开过程分组', exact: true }).last().click();
        await entry.locator('[data-item="live-tool"]').waitFor();
        const count = () => mock.calls.filter((call) => call.method === 'session/timeline').length;
        const initial = count();
        mock.failRefresh();
        if (scenario === 'completion-failure') {
          await page.locator('#message-input').focus();
          mock.finishAtomic();
        } else mock.grow();
        const failure = entry.locator('.read-error:visible');
        await failure.getByText('Injected latest failure', { exact: false }).waitFor();
        assert.equal(count(), initial + 1, 'failed latest must not issue an anchor read or auto-retry');
        if (scenario === 'completion-failure')
          await entry.getByRole('button', { name: '展开执行过程', exact: true }).waitFor();
        await failure.getByRole('button', { name: '重试', exact: true }).click();
        await failure.waitFor({ state: 'hidden' });
        if (scenario === 'completion-failure')
          await entry.getByText('Final assistant answer', { exact: true }).waitFor();
        assert.ok(count() > initial + 1, 'explicit retry rereads the failed tail');
        const positions = mock.calls
          .filter((call) => call.method === 'session/timeline')
          .slice(initial)
          .map((call) => call.params.position.kind);
        assert.equal(positions[0], 'latest');
        assert.equal(positions[1], 'latest', 'retry starts with failed latest, not its optional anchor');
      } else if (scenario === 'plain') {
        await entry.getByText('Final assistant answer', { exact: true }).waitFor();
        await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
        await page.waitForFunction(() =>
          document.querySelector('[data-turn="timeline-turn"] .message-status')?.hasAttribute('disabled'),
        );
        const status = entry.locator('.message-status').first();
        assert.equal(
          await status.getAttribute('aria-expanded'),
          null,
          'known empty process has no disclosure',
        );
        assert.equal(await status.locator('svg').count(), 0);
        assert.doesNotMatch(await status.innerText(), /执行过程|工具调用|文件|已加载/);
        assert.equal(await entry.locator('[data-process-group]').count(), 0);
        assert.equal(mock.calls.filter((call) => call.method === 'session/groupItems').length, 0);
      } else if (scenario === 'group-reading') {
        await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
        const groups = entry.locator('[data-process-group]');
        const viewport = entry.locator('.process-window');
        const readAndRestore = async (group, top) => {
          await group.getByRole('button', { name: '展开过程分组' }).click();
          await group.locator('[data-item]').first().waitFor({ state: 'attached' });
          await waitForGroupSlide(group);
          const saved = await group.evaluate(
            (group, top) =>
              new Promise((resolve) => {
                const node = group.closest('.process-window');
                node.addEventListener(
                  'scroll',
                  () =>
                    requestAnimationFrame(() => {
                      const bounds = node.getBoundingClientRect();
                      const item = [...group.querySelectorAll('[data-item]')].find(
                        (el) => el.getBoundingClientRect().bottom > bounds.top,
                      );
                      resolve({
                        id: item.dataset.item,
                        offset: item.getBoundingClientRect().top - bounds.top,
                      });
                    }),
                  { once: true },
                );
                node.dispatchEvent(new WheelEvent('wheel', { deltaY: -20, bubbles: true }));
                node.scrollTop += group.getBoundingClientRect().top - node.getBoundingClientRect().top + top;
              }),
            top,
          );
          // Reading history belongs to the Turn, not to two independent group scrollports.
          await entry.getByRole('button', { name: '收起执行过程', exact: true }).click();
          await viewport.waitFor({ state: 'hidden' });
          await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
          await page.waitForFunction(({ id, offset }) => {
            const item = document.querySelector(
              `[data-turn="timeline-turn"] [data-process-group] [data-item="${id}"]`,
            );
            const viewport = item?.closest('.process-window');
            return (
              viewport?.clientHeight > 0 &&
              Math.abs(item.getBoundingClientRect().top - viewport.getBoundingClientRect().top - offset) <= 1
            );
          }, saved);
        };
        await readAndRestore(groups.nth(0), 65);
        await readAndRestore(groups.nth(1), 140);
      } else if (scenario === 'virtual-tail') {
        await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
        const group = entry.locator('[data-process-group]');
        await group.getByRole('button', { name: '展开过程分组' }).click();
        const viewport = entry.locator('.process-window');
        const requests = () => mock.calls.filter((call) => call.method === 'session/groupItems');
        const first = group.locator('[data-item="virtual-100"]');
        await first.waitFor();
        const virtualHost = await first.evaluateHandle((node) => node.closest('[data-index]').parentElement);
        for (const [index, oldest] of [50, 0].entries()) {
          if (index) {
            await viewport.hover();
            await page.mouse.wheel(0, -10000);
          }
          await expectMemberRead(() => requests().slice(index + 1), 'before');
          assert.deepEqual(requests()[index + 1].params.position.cursor, cursor(virtualGroup[oldest + 50]));
          mock.deliverMembers('before');
          await page.waitForFunction(
            ([host, min]) => host.getBoundingClientRect().height >= min,
            [virtualHost, (150 - oldest) * 32 - 8],
          );
        }
        assert.deepEqual(
          requests().map((call) => call.params.position.kind),
          ['latest', 'before', 'before'],
        );
        await waitForGroupSlide(group);
        const geometry = await virtualHost.evaluate((node) => ({
          height: node.closest('.process-window').scrollHeight,
          heading: node.closest('[data-process-group]').firstElementChild.getBoundingClientRect().height,
          spacer: node.getBoundingClientRect().height,
          mounted: node.querySelectorAll('[data-item]').length,
        }));
        assert.equal(geometry.spacer, 150 * 32 - 8);
        assert.ok(
          geometry.height >= geometry.spacer + geometry.heading,
          'the shared window includes all virtual rows and the group heading',
        );
        assert.ok(
          await virtualHost.evaluate((node) => node.isConnected && node.querySelector('[data-index]')),
          'prepending pages keeps the same virtual host',
        );
        assert.ok(geometry.mounted < 60, 'the viewport does not mount all 150 Items');
        await viewport.evaluate((node) => {
          node.scrollTop = node.scrollHeight;
        });
        await group.locator('[data-item="virtual-149"]').waitFor({ state: 'attached' });
      } else if (scenario === 'group-stale') {
        await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
        await entry.getByRole('button', { name: '展开过程分组', exact: true }).first().click();
        await entry
          .locator('[data-process-group]')
          .first()
          .getByRole('status')
          .filter({ hasText: '正在加载' })
          .waitFor();
        const request = mock.calls.find((call) => call.method === 'session/groupItems');
        assert.equal(request.params.observed_session_id, session);
        assert.equal(request.params.session_id, session);
        assert.equal(request.params.branch_id, branch);
        mock.switchPrefix();
        await entry
          .getByRole('button', { name: '展开过程分组', exact: true })
          .first()
          .waitFor({ state: 'detached' });
        mock.deliverMembers('latest');
        await page.evaluate(
          () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
        );
        assert.equal(
          await entry.locator('[data-item="first-thought-5"]').count(),
          0,
          'a late group response cannot install items after a branch switch',
        );
      } else if (scenario === 'group-tail') {
        await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
        const group = entry.locator('[data-process-group]').first();
        const header = group.locator(':scope > button');
        const headingHeight = (await header.boundingBox()).height;
        await header.click();
        const loading = group.getByRole('status', { name: '' }).filter({ hasText: '正在加载' });
        await loading.waitFor();
        assert.equal((await loading.boundingBox()).height, headingHeight);
        const requests = () => mock.calls.filter((call) => call.method === 'session/groupItems');
        assert.deepEqual(
          requests().map((call) => call.params.position.kind),
          ['latest'],
        );
        mock.deliverMembers('latest');
        await loading.waitFor({ state: 'hidden' });
        const firstLoaded = group.locator('[data-item="first-thought-5"]');
        await firstLoaded.waitFor();
        const anchored = await header.evaluate((node) => {
          const port = node.closest('.process-window');
          return (
            port.scrollTop === 0 && node.getBoundingClientRect().top >= port.getBoundingClientRect().top - 1
          );
        });
        assert.ok(anchored, 'loading group rows leaves the heading at the top');
        await expectMemberRead(requests, 'before');
        assert.deepEqual(requests().at(-1).params.position.cursor, cursor(first[5]));
        const original = await firstLoaded.elementHandle();
        // The group header is now part of the scroll range. Read just below it so
        // the first loaded Item, not the heading, is the visible prepend anchor.
        const relativeTop = await original.evaluate((item) => {
          const viewport = item.closest('.process-window');
          return new Promise((resolve) => {
            viewport.addEventListener(
              'scroll',
              () =>
                requestAnimationFrame(() => {
                  resolve(item.getBoundingClientRect().top - viewport.getBoundingClientRect().top);
                }),
              { once: true },
            );
            viewport.scrollTop += item.getBoundingClientRect().top - viewport.getBoundingClientRect().top + 2;
          });
        });
        assert.ok(Math.abs(relativeTop + 2) <= 1, 'the first loaded row is the active reading anchor');
        mock.deliverMembers('before');
        const firstTool = group.locator('[data-item="first-tool"]');
        await firstTool.waitFor({ state: 'attached' });
        await page.waitForFunction(
          ([item, offset]) => {
            const host = item.closest('.process-window');
            return (
              host &&
              Math.abs(item.getBoundingClientRect().top - host.getBoundingClientRect().top - offset) <= 1
            );
          },
          [original, relativeTop],
        );
        assert.ok(
          await original.evaluate(
            (node) => node.isConnected && node === document.querySelector('[data-item="first-thought-5"]'),
          ),
          'prepending a cursor page preserves the same visible row and its offset',
        );
        assert.equal(
          (await firstTool.boundingBox()).height,
          headingHeight,
          'tool and group heading share the row unit',
        );
      } else if (scenario === 'partial') {
        await entry.getByText('Final assistant answer', { exact: true }).waitFor();
        await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
        await entry.getByText('Visible answer between groups', { exact: true }).waitFor();
        await entry.getByText('Final assistant answer', { exact: true }).waitFor();
        assert.equal(
          await entry.locator('[data-item="final-answer"]').count(),
          1,
          'partial directory cannot hide or duplicate the known final answer',
        );
      } else if (scenario === 'atomic') {
        await entry.getByRole('button', { name: '展开过程分组', exact: true }).last().click();
        await entry.locator('[data-item="live-tool"]').waitFor();
        assert.equal(
          await entry.locator('[data-item="final-answer"]').count(),
          0,
          'final text has not appeared in the running directory',
        );
        const count = (method) => mock.calls.filter((call) => call.method === method).length;
        const initial = {
          timeline: count('session/timeline'),
          groups: count('session/groupItems'),
          detail: count('session/itemDetail'),
        };
        assert.ok(initial.timeline > 0 && initial.groups > 0);
        await page.locator('#message-input').focus();
        mock.finishAtomic();
        await entry.getByRole('button', { name: '展开执行过程', exact: true }).waitFor();
        await entry.getByText('Final assistant answer', { exact: true }).waitFor();
        await page.waitForFunction(
          () => document.querySelector('[data-turn="timeline-turn"]')?.getAttribute('aria-busy') === 'false',
        );
        await page.evaluate(
          () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
        );
        assert.ok(
          count('session/timeline') > initial.timeline,
          'completion refreshes observed directory metadata',
        );
        assert.equal(
          count('session/groupItems'),
          initial.groups,
          'completion does not re-open group members',
        );
        assert.equal(count('session/itemDetail'), initial.detail, 'completion does not read private detail');
        assert.equal(await entry.locator('[data-item="final-answer"]').count(), 1);
      } else {
        const item = entry.locator(
          scenario === 'merge' ? '[data-item="second-tool"]' : '[data-item="live-text"]',
        );
        if (scenario === 'merge') {
          await page.waitForFunction(() => document.querySelectorAll('[data-process-group]').length === 3);
          await entry
            .locator('[data-process-group]')
            .nth(1)
            .getByRole('button', { name: '展开过程分组' })
            .click();
        }
        await item.waitFor();
        await item.evaluate((node) => {
          const focus = node.querySelector('a, button');
          if (!focus) throw new Error('protected item needs a focusable descendant');
          focus.focus();
          const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
          let text;
          while ((text = walker.nextNode()) && !text.textContent.trim()) {}
          const selection = getSelection();
          selection.setBaseAndExtent(text, 0, text, Math.min(3, text.length));
          const saved = {
            node,
            focus,
            anchor: selection.anchorNode,
            focusNode: selection.focusNode,
            start: selection.anchorOffset,
            end: selection.focusOffset,
            text: selection.toString(),
            removed: false,
            focusLost: false,
          };
          focus.addEventListener('focusout', () => {
            saved.focusLost = true;
          });
          saved.observer = new MutationObserver((records) => {
            for (const record of records)
              for (const removed of record.removedNodes)
                if ((removed === node || removed.contains(node)) && !node.isConnected) saved.removed = true;
          });
          saved.observer.observe(document.querySelector('.conversation'), { subtree: true, childList: true });
          window.__regression = saved;
        });
        if (scenario === 'merge') {
          mock.merge();
          await page.waitForFunction(() => document.querySelectorAll('[data-process-group]').length === 2);
        } else {
          mock.finishDirect();
          await page.waitForFunction(
            () =>
              document.querySelector('[data-turn="timeline-turn"]')?.getAttribute('aria-busy') === 'false',
          );
        }
        await page.evaluate(
          () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
        );
        const actual = await page.evaluate(() => {
          const s = window.__regression,
            selection = getSelection();
          return {
            connected: s.node.isConnected,
            removed: s.removed,
            focusLost: s.focusLost,
            focused: document.activeElement === s.focus,
            anchor: selection.anchorNode === s.anchor,
            focus: selection.focusNode === s.focusNode,
            start: selection.anchorOffset === s.start,
            end: selection.focusOffset === s.end,
            text: selection.toString(),
            expected: s.text,
          };
        });
        assert.ok(actual.expected);
        assert.deepEqual(
          actual,
          {
            connected: true,
            removed: false,
            focusLost: false,
            focused: true,
            anchor: true,
            focus: true,
            start: true,
            end: true,
            text: actual.expected,
            expected: actual.expected,
          },
          `${scenario} preserves the same connected Item, focus and selection`,
        );
      }
      assert.deepEqual(errors, []);
      await page.screenshot({ path: `${screenshots}/${scenario}.png`, fullPage: true });
    } catch (error) {
      await page
        .screenshot({ path: `${screenshots}/${scenario}-failure.png`, fullPage: true })
        .catch(() => {});
      console.error(
        'Scenario failure',
        scenario,
        JSON.stringify({ errors, calls: mock.calls.map(({ method, params }) => ({ method, params })) }),
      );
      console.error(
        'Turn DOM',
        await page
          .locator(`[data-turn="${turnId}"]`)
          .first()
          .evaluate((node) => node.outerHTML)
          .catch(() => 'missing'),
      );
      throw error;
    } finally {
      await context.close();
    }
  }
} finally {
  await browser?.close();
  await server.close();
}
