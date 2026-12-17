import { createEffect, createMemo, createSignal, on, onCleanup, onMount } from 'solid-js';
import type { Command } from './components/command-palette';
import { createDraft } from './session-draft';
import { forgetDeletedSessionRecovery } from './recovery';
import { bindCatalog } from './session-catalog';
import { bindSession } from './session-client';
import { memberTree, type MemberTreeData } from './members';
import type { SessionSummary } from './session-wire';
import { boardPath, botsPath, parseRoute, projectPath, sessionPath } from './navigation';
import { readLastSession, readPreference, writePreference } from './preferences';
import { closeDrawer, drawer } from './overlays';
import { writeProject } from './projects';
import { createWorkspace } from './panels';
import type { Models, Project } from './protocol';
import { RpcClient, RpcError } from './rpc-client';
import { bindNotificationSession, showCompletion } from './notifications';
import { sessionCompletion } from './session-completion';

/** Single owner of the connection, catalog and route-scoped observation. */
export function connectWorkspace(
  currentPath: () => string,
  navigate: (path: string, replace?: boolean) => void,
) {
  const rpc = new RpcClient();
  const catalog = bindCatalog(rpc);
  const drafts = new Map<string, ReturnType<typeof createDraft>>();
  const [instance, setInstance] = createSignal('');
  const [connecting, setConnecting] = createSignal(false);
  const [connectionError, setConnectionError] = createSignal('');
  const [detailError, setDetailError] = createSignal('');
  const [routeError, setRouteError] = createSignal('');
  const [modelError, setModelError] = createSignal('');
  const [models, setModels] = createSignal<Models>();
  const [members, setMembers] = createSignal<{ instance: string; tree: MemberTreeData }>();
  const [detailSource, setDetailSource] = createSignal<{
    session: string;
    state: ReturnType<typeof bindSession>['state'];
    ready: ReturnType<typeof bindSession>['ready'];
  }>();
  const [selection, select] = createSignal<{
    instance: string;
    epoch: number;
    summary: SessionSummary;
  }>();
  let disposed = false;
  let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
  let attempts = 0;
  let reconnectBlocked = false;
  function cancelReconnect() {
    clearTimeout(reconnectTimer);
    reconnectTimer = undefined;
  }
  function recover() {
    if (disposed || reconnectTimer !== undefined || connecting() || reconnectBlocked || rpc.terminalError)
      return;
    if (attempts >= 3) {
      setConnectionError('连接已断开，请刷新状态重连。草稿已保留。');
      return;
    }
    reconnectTimer = setTimeout(
      () => {
        reconnectTimer = undefined;
        void connect(false);
      },
      1000 * 2 ** attempts++,
    );
  }
  async function refreshModels() {
    const epoch = rpc.identity();
    setModelError('');
    try {
      const models = await rpc.call<Models>('model/list', {});
      if (rpc.identity() === epoch) setModels(models);
      return models;
    } catch (error) {
      if (rpc.identity() === epoch) setModelError(String(error));
      throw error;
    }
  }
  async function connect(explicit = true) {
    if (disposed || connecting()) return;
    cancelReconnect();
    if (explicit) {
      attempts = 0;
      reconnectBlocked = false;
    }
    setConnecting(true);
    setConnectionError('');
    setOrderError('');
    try {
      await rpc.connect();
      if (disposed) return;
      if (instance() !== rpc.instanceId) {
        select(undefined);
        setMembers(undefined);
        setInstance(rpc.instanceId);
      }
      setModels(undefined);
      void refreshModels().catch(() => {}); // The workspace displays the failure on project drafts.
      await catalog.open().catch(() => {}); // Catalog failures have their own recovery lifecycle.
      if (rpc.identity() !== undefined) attempts = 0;
    } catch (error) {
      if (!disposed) {
        setConnectionError(String(error));
        // An incompatible protocol is not a transient connection failure.
        reconnectBlocked = error instanceof RpcError && error.kind === 'Conflict';
        rpc.disconnect();
      }
    } finally {
      setConnecting(false);
      if (rpc.identity() === undefined) recover();
    }
  }
  rpc.onDisconnect = () => {
    setConnectionError('连接已断开');
    recover();
  };
  const visibility = () => {
    if (!document.hidden && rpc.identity() === undefined && !reconnectBlocked && !rpc.terminalError)
      void connect();
  };
  onMount(() => {
    document.addEventListener('visibilitychange', visibility);
    void connect();
  });
  onCleanup(() => {
    disposed = true;
    cancelReconnect();
    document.removeEventListener('visibilitychange', visibility);
    catalog.dispose();
    rpc.disconnect();
  });
  // A catalog watch can fail independently of the socket or the session watch.
  // Reopen only that read, with bounded backoff; never replay business mutations.
  let catalogAttempts = 0;
  createEffect(
    on([() => rpc.identity(), catalog.ready, catalog.failure], ([epoch, ready, failure], previous) => {
      if (ready || epoch !== previous?.[0]) catalogAttempts = 0;
      if (epoch === undefined || ready || !failure || catalogAttempts >= 3) return;
      const timer = setTimeout(() => void catalog.open().catch(() => {}), 1000 * 2 ** catalogAttempts++);
      onCleanup(() => clearTimeout(timer));
    }),
  );

  const route = createMemo(() => parseRoute(currentPath()));
  let restoringSession: string | undefined;
  const sessionId = createMemo(() => {
    const current = route();
    return current.kind === 'session'
      ? current.sessionId
      : current.kind === 'board'
        ? current.previewId
        : undefined;
  });
  onCleanup(bindNotificationSession(sessionId));
  createEffect(
    on(
      () => (catalog.ready() ? catalog.snapshot() : undefined),
      (next, previous) => {
        if (!next || previous?.watch_id !== next.watch_id || previous.sessions === next.sessions) return;
        const before = new Map(previous.sessions.map((session) => [session.id, session]));
        for (const session of next.sessions) {
          const message = sessionCompletion(before.get(session.id), session);
          if (message) void showCompletion(session, message);
        }
      },
    ),
  );
  createEffect(
    on([sessionId, () => rpc.identity()], ([id, epoch]) => {
      setRouteError('');
      if (id !== restoringSession) restoringSession = undefined;
      if (!id || id !== selection()?.summary.id) select(undefined);
      if (!id || epoch === undefined) return;
      const server = rpc.instanceId;
      let active = true;
      onCleanup(() => {
        active = false;
      });
      const snapshot = catalog.ready() ? catalog.snapshot() : undefined;
      const known =
        snapshot?.sessions.find((row) => row.id === id) ??
        snapshot?.bots.find((row) => row.session.id === id)?.session;
      if (known) {
        restoringSession = undefined;
        select({ instance: server, epoch, summary: known });
        return;
      }
      void rpc.call<SessionSummary>('session/read', { session_id: id }).then(
        (summary) => {
          if (active && rpc.identity() === epoch && sessionId() === id) {
            restoringSession = undefined;
            select({ instance: server, epoch, summary });
          }
        },
        (error: unknown) => {
          if (active && rpc.identity() === epoch && sessionId() === id) {
            select(undefined);
            setRouteError(String(error));
            if (error instanceof RpcError && (error.kind === 'NotFound' || error.kind === 'InvalidParams')) {
              if (readLastSession() === id) writePreference('ash.last-session', null);
              if (restoringSession === id && route().kind === 'session') {
                restoringSession = undefined;
                navigate('/', true);
              }
            }
          }
        },
      );
    }),
  );
  // A committed history edit changes the observed scope, including in other windows.
  createEffect(() => {
    const point = selection();
    if (!point || !catalog.ready() || point.epoch !== rpc.identity()) return;
    const row = catalog.snapshot()?.sessions.find((row) => row.id === point.summary.id);
    if (row && row.selected_branch_id !== point.summary.selected_branch_id)
      select({ ...point, summary: row });
  });
  const selected = () => {
    const point = selection();
    return point && point.summary.id === sessionId() && point.instance === instance() ? point : undefined;
  };
  // Keep the last authorized tree across a member-to-member route change while
  // the new detail watch opens. No data is borrowed from the catalog.
  const tree = createMemo(() => {
    const current = members();
    const id = sessionId();
    if (!id || routeError() || current?.instance !== instance() || !current.tree.byId.has(id)) return;
    if (current.tree.byId.size > 1) return current.tree;
  });
  const detail = createMemo(() => {
    const source = detailSource();
    if (source && source.session === sessionId()) return source.state();
  });
  const tasks = () => detail()?.tasks;
  const sidePanel = () => !!project();
  const open = (path: string) => {
    if (drawer() === 'projects') closeDrawer();
    if (path !== currentPath()) navigate(path);
  };
  const projectDraftId = () => {
    const current = route();
    return current.kind === 'project' || current.kind === 'board-project' ? current.projectId : undefined;
  };
  const board = () => route().kind === 'board' || route().kind === 'board-project';
  let lookupBotProject: ((id: string) => Project | undefined) | undefined;
  const project = () => {
    const session = selected()?.summary;
    const id = projectDraftId() ?? session?.project_id;
    return (
      catalog.snapshot()?.projects.find((row) => row.id === id) ??
      (session && lookupBotProject?.(session.root_id))
    );
  };
  const resourceDirectory = createMemo(() => {
    if (!rpc.hostResources() || rpc.instanceId !== instance()) return;
    const target = project();
    if (target && !target.archived) return target.directory;
  });
  const panel = createMemo(
    on([sessionId, projectDraftId, resourceDirectory, instance], ([id, , directory]) =>
      createWorkspace(() => id ?? null, directory),
    ),
  );
  function lastProjectPath() {
    const id = readPreference('ash.last-project');
    return id && catalog.snapshot()?.projects.some((row) => row.id === id && !row.archived)
      ? projectPath(id)
      : '/';
  }
  function lastSessionPath() {
    const id = readLastSession();
    return id ? sessionPath(id) : lastProjectPath();
  }
  // Persist the actual router position, not just clicks (direct URLs and history count too).
  // Bot sessions aren't in the ordinary project directory and must not replace its position.
  createEffect(() => {
    const current = route();
    if (current.kind === 'board' || current.kind === 'board-project') {
      writePreference('ash.last-board', currentPath());
    } else if (catalog.ready()) {
      const summary = selected()?.summary;
      const id = current.kind === 'project' ? current.projectId : summary?.project_id;
      if (!id || !catalog.snapshot()?.projects.some((row) => row.id === id && !row.archived)) return;
      if (current.kind === 'project') {
        writePreference('ash.last-project', id);
        writePreference('ash.last-session', null);
      } else if (current.kind === 'session' && summary && !summary.archived) {
        writePreference('ash.last-project', id);
        writePreference('ash.last-session', JSON.stringify({ id: summary.id }));
      }
    }
  });
  // The first home load restores the ordinary session/project. Explicit routes win.
  let initial = true;
  createEffect(() => {
    if (!initial) return;
    if (route().kind !== 'home') initial = false;
    else if (catalog.ready()) {
      initial = false;
      const id = readLastSession();
      restoringSession = id ?? undefined;
      const path = id ? sessionPath(id) : lastProjectPath();
      if (path !== '/') navigate(path, true);
    }
  });
  function openMode(mode: 'session' | 'board' | 'bots') {
    if (mode === 'session') open(lastSessionPath());
    else if (mode === 'board') {
      const saved = readPreference('ash.last-board');
      const last = saved && parseRoute(saved);
      open(saved && last && (last.kind === 'board' || last.kind === 'board-project') ? saved : boardPath());
    } else navigate(botsPath());
  }
  const draftKey = () => {
    const session = selected()?.summary;
    if (session) return `branch:${session.id}:${session.selected_branch_id}`;
    const projectId = projectDraftId();
    if (projectId && project()) return `project:${projectId}`;
  };
  const owner = createMemo(() => {
    const key = draftKey();
    return key && `${instance()}:${key}`;
  });
  const alert = () =>
    connectionError() ||
    routeError() ||
    catalog.failure()?.message ||
    detailError() ||
    orderError() ||
    (projectDraftId() ? modelError() : '');
  const missing = () => {
    if (sessionId()) return routeError() ? '此会话不可用' : '正在读取会话…';
    if (!catalog.ready()) return '正在读取目录…';
    return projectDraftId() ? '此项目不可用' : '选择一个项目或会话';
  };
  function bindPane(key: string) {
    const session = selected()?.summary;
    const binding =
      session && bindSession(rpc, { session_id: session.id, branch_id: session.selected_branch_id });
    if (session && binding) {
      const source = { session: session.id, state: binding.state, ready: binding.ready };
      setDetailSource(source);
      onCleanup(() => setDetailSource((current) => (current === source ? undefined : current)));
    }
    const slot = draftKey()!;
    const draft = drafts.get(slot) ?? createDraft(slot);
    drafts.set(slot, draft);
    createEffect(() => {
      const epoch = rpc.identity();
      if (!binding || epoch === undefined || selected()?.epoch !== epoch) return;
      let current = true;
      setDetailError('');
      void binding.open().catch((error: unknown) => {
        if (current) setDetailError(String(error));
      });
      onCleanup(() => {
        current = false;
      });
    });
    createEffect(() => {
      const issue = binding?.fault();
      if (issue) setDetailError(issue.message);
    });
    createEffect(
      on(
        [() => binding?.state()?.session, () => binding?.state()?.members, () => binding?.fault()],
        ([self, related, issue]) => {
          if (issue?.kind === 'Forbidden' || issue?.kind === 'NotFound') setMembers(undefined);
          else if (self && related) setMembers({ instance: instance(), tree: memberTree(self, related) });
        },
      ),
    );
    onCleanup(() => {
      binding?.dispose();
      setDetailError('');
    });
    const current = () => !disposed && owner() === key;
    const openSession = (id: string) => {
      if (current()) open(board() ? boardPath(id) : sessionPath(id));
    };
    return { binding, draft, current, openSession };
  }
  const session = () => detail()?.session ?? selected()?.summary;
  const [sessionCommands, setSessionCommands] = createSignal<() => Command[]>();
  function registerCommands(commands: () => Command[]) {
    setSessionCommands(() => commands);
    return () => setSessionCommands((registered) => (registered === commands ? undefined : registered));
  }
  const [orderBusy, setOrderBusy] = createSignal(false);
  const [orderError, setOrderError] = createSignal('');
  async function reorderProject(id: string, before: string | null) {
    if (orderBusy() || !catalog.ready()) return;
    setOrderBusy(true);
    setOrderError('');
    try {
      await writeProject(rpc, { kind: 'reorder', project_id: id, before_project_id: before });
    } catch (issue) {
      setOrderError(String(issue));
    } finally {
      setOrderBusy(false);
    }
  }
  function knownSessionFamily(root: string) {
    const ids = new Set([root]);
    const observed = detail();
    for (const member of [...sessions(), ...(tree()?.byId.values() ?? []), ...(observed?.members ?? [])])
      if (member.root_id === root) ids.add(member.id);
    const current = session();
    if (current?.root_id === root) ids.add(current.id);
    return [...ids];
  }
  async function forgetDeletedSessions(ids: readonly string[]) {
    const forgotten = new Set(ids);
    const pending: Promise<void>[] = [];
    for (const [key, draft] of drafts) {
      if (!ids.some((id) => key.startsWith(`branch:${id}:`))) continue;
      pending.push(draft.retire());
      drafts.delete(key);
    }
    const last = readLastSession();
    if (last && forgotten.has(last)) writePreference('ash.last-session', null);
    const lastBoard = parseRoute(readPreference('ash.last-board') ?? '');
    if (lastBoard.kind === 'board' && lastBoard.previewId && forgotten.has(lastBoard.previewId))
      writePreference('ash.last-board', null);
    const current = sessionId();
    if (current && forgotten.has(current)) navigate(board() ? boardPath() : '/', true);
    await Promise.all(pending);
    await forgetDeletedSessionRecovery(ids);
  }
  const projects = () => catalog.snapshot()?.projects ?? [];
  const sessions = () => catalog.snapshot()?.sessions ?? [];
  return {
    rpc,
    connect,
    connecting,
    sessionId,
    session,
    project,
    panel,
    owner,
    route,
    board,
    open,
    openMode,
    bindPane,
    projects,
    sessions,
    models,
    refreshModels,
    setBotProjectLookup: (lookup: (id: string) => Project | undefined) => {
      lookupBotProject = lookup;
    },
    ready: catalog.ready,
    archiveVersion: catalog.archiveVersion,
    botVersion: catalog.botVersion,
    botFacts: () => catalog.snapshot()?.bots ?? [],
    scheduleVersion: catalog.scheduleVersion,
    detail,
    detailReady: () => detailSource()?.session === sessionId() && !!detailSource()?.ready(),
    commands: () => sessionCommands()?.() ?? [],
    resumeQueue: () => sessionCommands()?.().find(({ id }) => id === 'queue-resume'),
    registerCommands,
    reorderProject,
    orderBusy,
    knownSessionFamily,
    forgetDeletedSessions,
    tree,
    tasks,
    sidePanel,
    alert,
    missing,
  };
}

export type SessionWorkspace = ReturnType<typeof connectWorkspace>;
