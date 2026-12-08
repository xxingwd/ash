const protocolVersion = 22;

export function anchorHistory(page, turnId) {
  const index = page.range.turn_ids.indexOf(turnId);
  if (index < 0) throw new Error(`History has no turn ${turnId}`);
  const turn = page.turns.find((value) => value.id === turnId);
  if (!turn) throw new Error(`History has no turn data ${turnId}`);
  const copy = page.range.copy_items?.[turnId];
  return {
    range: {
      ...page.range,
      turn_ids: [turnId],
      visible_ends: [page.range.visible_ends[index]],
      before: index > 0 ? turnId : page.range.before,
      after: index + 1 < page.range.turn_ids.length ? turnId : page.range.after,
      copy_items: copy ? { [turnId]: copy } : {},
    },
    turns: [turn],
    items: page.items.filter((item) => item.turn_id === turnId),
  };
}

const metadataBySocket = new WeakMap();

export class FixtureMetadata {
  projects = new Map();
  sessions = new Map();
  branches = new Map();
  histories = new Map();

  seed({ scope, projects, sessions, branches, history }) {
    if (scope.kind === 'project') {
      for (const [id, session] of this.sessions) {
        if (session.project_id === scope.project_id) this.sessions.delete(id);
      }
    }
    for (const project of projects) this.projects.set(project.id, project);
    for (const session of sessions) this.sessions.set(session.id, session);
    if (scope.kind === 'session') {
      const id = scope.session_id;
      this.branches.set(id, new Map(branches.map((branch) => [branch.id, branch])));
      if (history) this.histories.set(id, history);
      else this.histories.delete(id);
    }
  }

  read(method, params) {
    const found = (value) => {
      if (!value) throw Object.assign(new Error('not found'), { kind: 'NotFound' });
      return value;
    };
    const withChildren = (row) => ({
      ...row,
      child_count: [...this.sessions.values()].filter(
        (child) => child.parent_id === row.id && !child.archived,
      ).length,
    });
    switch (method) {
      case 'project/list':
        return [...this.projects.values()];
      case 'project/read':
        return found(this.projects.get(params.project_id));
      case 'project/sessions':
        return [...this.sessions.values()]
          .filter((s) => s.project_id === params.project_id && !s.parent_id)
          .map(withChildren);
      case 'session/read':
        return withChildren(found(this.sessions.get(params.session_id)));
      case 'session/archived':
        return [...this.sessions.values()].filter((s) => s.archived).map(withChildren);
      case 'session/collaboration': {
        const target = found(this.sessions.get(params.session_id));
        return [...this.sessions.values()].filter((s) => s.root_id === target.root_id).map(withChildren);
      }
      case 'session/branches': {
        const target = found(this.sessions.get(params.session_id));
        return [
          ...(this.branches.get(target.id)?.values() ?? [
            { id: target.selected_branch_id, session_id: target.id, fork: null, head: null },
          ]),
        ];
      }
      default:
        return undefined;
    }
  }
}

export function seedFixture(socket, value) {
  metadataBySocket.get(socket).seed(value);
}

export function setFixtureBranch(metadata, branch) {
  if (!metadata.branches.has(branch.session_id)) metadata.branches.set(branch.session_id, new Map());
  metadata.branches.get(branch.session_id).set(branch.id, branch);
}

export function fixtureMetadata(socket) {
  return metadataBySocket.get(socket);
}

export function notifyChange(socket, scope, event) {
  notify(socket, 'event', { scope: typeof scope === 'string' ? JSON.parse(scope) : scope, event });
}

export async function mockTurnRpc(
  page,
  handler,
  { initialize = true, queue = false, history = false, metadata = new FixtureMetadata(), readMetadata } = {},
) {
  const sockets = new Set();
  sockets.calls = [];
  sockets.metadata = metadata;
  await page.routeWebSocket('**/rpc', (socket) => {
    sockets.add(socket);
    metadataBySocket.set(socket, metadata);
    socket.onClose(() => sockets.delete(socket));
    socket.onMessage(async (raw) => {
      const request = JSON.parse(String(raw));
      const reply = async (call) => {
        if (!Object.hasOwn(call, 'id')) return null;
        sockets.calls.push(call);
        const response = { jsonrpc: '2.0', id: call.id };
        try {
          if (call.method === 'initialize' && initialize)
            return {
              ...response,
              result: { protocol_version: protocolVersion, instance_id: 'fixture-instance' },
            };
          if (call.method === 'session/queue' && !queue)
            return {
              ...response,
              result: {
                branch_id: call.params.branch_id,
                after: call.params.after ?? null,
                turns: [],
                items: [],
                next: null,
              },
            };
          if (call.method === 'subscription/subscribe' || call.method === 'subscription/unsubscribe') {
            if (!call.params.scope || Object.keys(call.params).length !== 1)
              throw new Error('subscription params must contain only the scope');
            await handler(call, socket, metadata);
            return { ...response, result: null };
          }
          const direct = readMetadata
            ? await readMetadata(call, metadata)
            : metadata.read(call.method, call.params);
          if (direct !== undefined) return { ...response, result: direct };
          if (call.method === 'session/history' && call.params.position.kind === 'latest' && !history) {
            const page = metadata.histories.get(call.params.session_id);
            return {
              ...response,
              result: page ?? {
                range: {
                  branch_id: call.params.branch_id,
                  visible_cursor: null,
                  visible_ends: [],
                  messages_complete: true,
                  turn_ids: [],
                  before: null,
                  after: null,
                },
                turns: [],
                items: [],
              },
            };
          }
          const branchWrite = [
            'session/edit',
            'session/fork',
            'session/regenerate',
            'branch/select',
          ].includes(call.method);
          const previousSession = branchWrite ? metadata.sessions.get(call.params.session_id) : undefined;
          const previousBranches = branchWrite ? metadata.branches.get(call.params.session_id) : undefined;
          const result = await handler(call, socket, metadata);
          if (
            branchWrite &&
            previousSession &&
            metadata.sessions.get(call.params.session_id) === previousSession &&
            metadata.branches.get(call.params.session_id) === previousBranches
          ) {
            metadata.sessions.set(result.session.id, result.session);
            metadata.branches.set(
              result.session.id,
              new Map(result.branches.map((branch) => [branch.id, branch])),
            );
          }
          return { ...response, result };
        } catch (error) {
          return {
            ...response,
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

export function notify(socket, method, params) {
  socket.send(JSON.stringify({ jsonrpc: '2.0', method, params }));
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
    await call('initialize', { protocol_version: protocolVersion });
    return await call(method, params);
  } finally {
    socket.close();
  }
}
