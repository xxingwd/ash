export const zeroUsage = { input_tokens: 0, output_tokens: 0, generation_ms: 0 };
export function makeTurnSession(id, projectId, values = {}) {
  return {
    id,
    project_id: projectId,
    workspace_id: projectId,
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
    active_turn_id: null,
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
export function turnSnapshot(scope, projects, sessions, text) {
  const snapshot = {
    scope,
    projects: projects.filter(
      (project) =>
        scope.kind === 'projects' ||
        (scope.kind === 'session' &&
          sessions.some((session) => session.id === scope.session_id && session.project_id === project.id)),
    ),
    sessions: sessions.filter((session) =>
      scope.kind === 'project'
        ? session.project_id === scope.project_id
        : scope.kind === 'session' &&
          session.root_id === sessions.find((view) => view.id === scope.session_id)?.root_id,
    ),
    branches: [],
    turns: [],
    items: [],
    history: null,
    queue_next: null,
    queue_range_id: null,
  };
  if (scope.kind !== 'session') return snapshot;
  const session = sessions.find((view) => view.id === scope.session_id);
  if (!session) return snapshot;
  const branch = { id: session.selected_branch_id, session_id: session.id, fork: null, head: null };
  snapshot.branches.push(branch);
  if (text === undefined) return snapshot;
  const turnId = `${session.id}-turn`;
  const cursor = { kind: 'end_of_turn', turn_id: turnId };
  const output = `${session.id}-output`;
  const state = {
    kind: 'finished',
    execution: 'conversation',
    started_at: session.created_at,
    finished_at: session.created_at,
    parent: null,
    result: { kind: 'stopped', reason: 'end_turn' },
    usage: zeroUsage,
    consumed_through: null,
  };
  branch.head = { kind: 'fixed', cursor };
  snapshot.turns.push({
    id: turnId,
    session_id: session.id,
    branch_id: branch.id,
    created_at: session.created_at,
    state,
    has_output: true,
    stats: { tool_calls: 0, edited_files: 0, coverage: 'complete' },
  });
  snapshot.items.push({
    id: output,
    turn_id: turnId,
    position: 0,
    durability: 'confirmed',
    body: {
      kind: 'message',
      source: { kind: 'assistant' },
      content: [{ kind: 'text', text, truncated: false }],
      submission: null,
      reply_to: null,
      has_detail: false,
    },
  });
  snapshot.history = {
    range_id: `${turnId}-history`,
    branch_id: branch.id,
    visible_cursor: cursor,
    visible_ends: [cursor],
    messages_complete: true,
    turn_ids: [turnId],
    before: null,
    after: null,
  };
  return snapshot;
}
