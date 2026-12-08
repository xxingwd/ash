import { v4 as newId } from 'uuid';
import { restoreTerminals } from './terminal-state';
import { batch } from 'solid-js';
import { readLastSession, readPreference, writePreference } from './preferences';
import { recoveryEvents, type BranchAction, type BranchRequest } from './recovery';
import {
  beginAction,
  findSessionView,
  sessionMutations,
  forgetSessionInput,
  clearOperation,
  saveOperation,
  finishSubmission,
  finishBranch,
  finishStart,
  saveStart,
  saveSubmission,
  saveInput,
  visitProject,
  endAction,
  messageInput,
  sessionViews,
  visitSession,
} from './session-view';
import type { SessionView } from './session-view';
import { forgetReadings, readingFor, requestPaneFocus, boardFilters, saveBoardFilters } from './pane-state';
import { branchReady, cancellableTurn, compactReady, modelReady, sendReady } from './pane-target';
import type { ArchiveBatch, PaneOrigin } from './actions';
import { rpc, RpcError } from './rpc';
import { subscriptions } from './subscriptions';
import { queueReader } from './queue-reader';
import { HistoryReader } from './history-reader';
import { bindActions } from './actions';
import { revealRight } from './layout';
import {
  facts,
  externalBotOwners,
  isExternalBotSession,
  ui,
  projectRegistry,
  projectOrderBusy,
  setProjectOrderBusy,
  orderProjects,
  projects,
  archives,
  header,
  conversation,
  queue,
  agents,
  observeView,
  unread,
  sessionWatched,
  boardPreview,
  directoryMutationBlocked,
  paneShows,
  previewView,
  type BoardPreview,
  type SessionRouteStatus,
} from './store';
import { copyText } from './clipboard';
import { setNotice, closeDrawer, drawer } from './overlays';
import { closeContextMenu } from './components/context-menu';
import type { Project, Models, BranchChange, Input, TurnCursor } from './protocol';
import type { Change } from './protocol';
import type { ScopeFacts } from './state';
import { parseRoute, projectPath, sessionPath, boardPath, boardProjectPath, botsPath } from './navigation';
import { notifyCompletion } from './notifications';
import { loadBot, loadBotForSession } from './bots-api';
import { ApiError } from './api';

type NavigationPort = {
  path: () => string;
  navigate: (path: string, replace: boolean) => void;
};

type Controller = {
  routeChanged: (path: string) => void;
  dispose: () => void;
};

type BranchIntent = { target: string } & (
  | { action: 'fork'; cursor: TurnCursor }
  | { action: Exclude<BranchAction, 'fork'> }
);

function newBranchRequest(intent: BranchIntent, sessionId: string, revision: string): BranchRequest {
  const { action, target } = intent;
  const params = {
    session_id: sessionId,
    branch_id: action === 'select' ? target : newId(),
    expected_revision: revision,
  };
  switch (action) {
    case 'fork':
      return { action, target, params: { ...params, after_cursor: intent.cursor } };
    case 'edit':
      return { action, target, params: { ...params, item_id: target } };
    case 'regenerate':
      return { action, target, params: { ...params, turn_id: target, input_item_id: newId() } };
    case 'select':
      return { action, target, params };
  }
}

function matchesBranch(request: BranchRequest, intent: BranchIntent): boolean {
  if (request.action !== intent.action || request.target !== intent.target) return false;
  if (request.action !== 'fork' || intent.action !== 'fork') return true;
  const saved = request.params.after_cursor;
  const cursor = intent.cursor;
  return (
    saved.kind === cursor.kind &&
    saved.turn_id === cursor.turn_id &&
    (saved.kind !== 'through_item' || (cursor.kind === 'through_item' && saved.item_id === cursor.item_id))
  );
}

export function initialize(navigation: NavigationPort): Controller {
  let starting = false;
  let disposed = false,
    frame: number | null = null,
    reconnect: ReturnType<typeof setTimeout> | null = null,
    attempts = 0;
  let hydrated = false;
  let initialRoute = true;
  let selectionVersion = 0;
  let sessionRouteLookup: AbortController | undefined;
  let selectionObservation: ReturnType<typeof subscriptions.retain> | undefined;
  let projectRevision = 0;
  const checking = new WeakMap<SessionView, object>();
  const projectSubscriptions = new Map<string, ReturnType<typeof subscriptions.retain>>();
  const dirtyDrafts = new Set<SessionView>();
  let draftTimer: ReturnType<typeof setTimeout> | undefined;
  const dirty = new Set<() => void>();
  function flush() {
    if (disposed) return;
    if (frame !== null) cancelAnimationFrame(frame);
    frame = null;
    const pending = [...dirty];
    dirty.clear();
    batch(() => {
      for (const notify of pending) notify();
    });
  }
  function schedulePublish(...notifications: (() => void)[]) {
    if (disposed) return;
    for (const notify of notifications) dirty.add(notify);
    if (frame === null) frame = requestAnimationFrame(flush);
  }
  function publish(...selected: [typeof header, ...(typeof header)[]]) {
    schedulePublish(...selected.map((channel) => channel.publish));
  }
  function publishConversation(sessionId: string) {
    if (sessionWatched(sessionId)) publish(header, conversation);
  }
  function publishChange(event: Change) {
    switch (event.kind) {
      case 'archives_changed':
        publish(archives);
        break;
      case 'history_changed':
        publishConversation(event.session_id);
        break;
      case 'turn_changed':
      case 'items_changed':
        break;
      case 'items_removed':
        publishConversation(event.session_id);
        break;
      case 'timeline_changed':
        publishConversation(event.session_id);
        break;
      case 'queue_changed':
        publish(queue);
        break;
      case 'session_deleted':
        publish(projects, agents, queue);
        break;
    }
  }
  function refreshQueue(sessionId: string) {
    void queueReader
      .invalidate(sessionId)
      .then(confirmInput)
      .catch((error) => {
        if (sessionWatched(sessionId)) report(error);
      });
  }
  function installMetadata(metadata: ScopeFacts) {
    if (metadata.scope.kind === 'projects') {
      projectRevision++;
      projectRegistry.clear();
      for (const project of metadata.projects) {
        projectRegistry.set(project.id, project);
      }
      if (!starting) void loadSidebar(startup).catch(report);
    }
    const previousBranches = new Map(
      metadata.sessions.map((session) => [session.id, facts.sessions.get(session.id)?.selected_branch_id]),
    );
    for (const session of metadata.sessions) {
      const previous = facts.sessions.get(session.id);
      if (
        facts.sessionPresence(session.id) === 'deleted' ||
        (previous && BigInt(previous.revision) > BigInt(session.revision))
      )
        continue;
      const edit = findSessionView(session.id)?.pendingBranch;
      const content = facts.existingContent(session.id);
      if (
        previous &&
        content &&
        edit?.action === 'edit' &&
        session.selected_branch_id === edit.params.branch_id &&
        previous.selected_branch_id !== session.selected_branch_id
      ) {
        const branch = metadata.branches.find(({ id }) => id === session.selected_branch_id);
        if (branch) {
          if (branch.fork) content.retainEditPrefix(branch.id, branch.fork);
        } else {
          // A directory row can acknowledge our new branch ID before its fork arrives.
          // The edited Turn's parent precedes the input even for an in-Turn edit.
          const item = content.items.get(edit.target);
          const turn = item && content.turns.get(item.turn_id);
          if (turn?.state.kind === 'finished' && turn.state.parent)
            content.retainEditPrefix(session.selected_branch_id, turn.state.parent);
        }
      }
      observeView(session);
      void notifyCompletion(previous, session);
    }
    facts.installMetadata(metadata);
    if (
      !metadata.rowsOnly &&
      metadata.scope.kind === 'session' &&
      subscriptions.observesContent(metadata.scope.session_id) &&
      !facts.content(metadata.scope.session_id).sessionScope
    )
      facts.content(metadata.scope.session_id).observe();
    for (const session of metadata.sessions) {
      const previous = previousBranches.get(session.id);
      const current = facts.sessions.get(session.id)?.selected_branch_id;
      if (subscriptions.observesContent(session.id) && previous && previous !== current) {
        refreshQueue(session.id);
        void historyReader.invalidate(session.id);
      }
    }
    confirmInput();
    publish(projects);
    if (metadata.scope.kind === 'projects') publish(header);
    else {
      publish(agents, queue);
      for (const session of metadata.sessions) publishConversation(session.id);
    }
  }
  function forgetSession(id: string, projectId?: string) {
    publishConversation(id);
    const view = sessionViews.get(id);
    const project = view?.projectId ?? findSessionView(id)?.projectId ?? projectId;
    if (project) forgetReadings(`${project}/${id}`);
    if (view) dirtyDrafts.delete(view);
    void forgetSessionInput(id, project).catch(report);
    subscriptions.forgetSession(id);
    externalBotOwners.delete(id);
    unread.delete(id);
    sessionViews.delete(id);
    if (ui.opened === view) {
      ui.opened = null;
      publish(header, conversation);
      if (ui.surface.kind === 'bots') {
        if (id === ui.surface.rootId) {
          ui.surface = { kind: 'bots' };
          closeDrawer(false);
          setPath(botsPath(), true);
        } else if (ui.surface.rootId) setPath(sessionPath(ui.surface.rootId), true);
      } else {
        if (ui.surface.kind !== 'board') showSessionRoute('missing', id);
        writePreference('ash.last-session', null);
      }
    }
    const preview = boardPreview();
    if ((preview.kind === 'session' || preview.kind === 'missing') && preview.id === id) {
      ui.surface = { kind: 'board', preview: { kind: 'missing', id } };
    }
  }
  function change(event: Change) {
    if (event.kind === 'items_removed')
      historyReader.removeItems(event.session_id, event.turn_id, event.item_ids);
    const deleted = event.kind === 'session_deleted' ? facts.sessions.get(event.session_id) : null;
    facts.apply(event);
    if (event.kind === 'items_removed')
      requestAnimationFrame(() => facts.existingContent(event.session_id)?.trim());
    if (event.kind === 'history_changed') void historyReader.invalidate(event.session_id);
    if (event.kind === 'turn_changed') void historyReader.invalidateTurn(event.session_id, event.turn_id);
    if (event.kind === 'items_changed') {
      for (const itemId of event.item_ids) subscriptions.detailChanged(event.session_id, itemId);
      void historyReader.invalidateItems(event.session_id, event.turn_id, event.item_ids);
    }
    if (event.kind === 'items_removed')
      for (const itemId of event.item_ids) subscriptions.detailRemoved(event.session_id, itemId);
    if (event.kind === 'queue_changed') refreshQueue(event.session_id);
    if (event.kind === 'session_deleted') forgetSession(event.session_id, deleted?.project_id);
    confirmInput();
    publishChange(event);
  }
  const report = (error: unknown) => setNotice(error instanceof Error ? error.message : String(error));
  const historyReader = new HistoryReader(
    facts,
    rpc,
    subscriptions,
    (sessionId, source) => {
      if (source === 'refresh') {
        const view = sessionViews.get(sessionId);
        if (view && !historyReader.error(sessionId)) view.loaded = true;
        confirmInput();
      }
      publishConversation(sessionId);
      requestAnimationFrame(() => facts.existingContent(sessionId)?.trim());
    },
    report,
    (sessionId) => {
      confirmInput();
      publishConversation(sessionId);
      publish(queue);
    },
    schedulePublish,
  );

  let recoveryWarning: Error | null = null;
  const reportRecovery = (error: Error) => {
    recoveryWarning = error;
    report(error);
  };
  const resetNotice = () => setNotice(recoveryWarning?.message ?? '');
  recoveryEvents.onError = reportRecovery;
  function confirmInput() {
    for (const view of sessionViews.values()) {
      const pending = view.uncertain;
      if (!pending || pending.session !== view.sessionId) continue;
      const item = view.content?.items.get(pending.id);
      if (
        !item ||
        view.content?.turns.get(item.turn_id)?.session_id !== pending.session ||
        item.body.kind !== 'message' ||
        item.body.source.kind !== 'user' ||
        view.inflight.send ||
        checking.get(view) === pending
      )
        continue;
      // Effective mode may have changed through promotion; only the server can check the original identity.
      const ticket = {};
      checking.set(view, pending);
      view.inflight.send = ticket;
      publish(header);
      void rpc
        .call('session/send', {
          branch_id: pending.branch,
          input_item_id: pending.id,
          input: pending.input,
          mode: pending.mode,
        })
        .then(async () => {
          if (view.uncertain === pending) await confirmSubmission(view, pending.id);
        })
        .catch(async (error) => {
          if (disposed || view.disposed || view.uncertain !== pending) return;
          if (error instanceof RpcError && error.kind !== 'OutcomeUnknown') {
            try {
              await clearOperation(view, 'uncertain', pending);
            } catch (storageError) {
              report(storageError);
              return;
            }
          }
          if (paneShows(ui.surface.kind === 'board' ? 'preview' : 'primary', view)) report(error);
        })
        .finally(() => {
          if (view.inflight.send === ticket) view.inflight.send = null;
          publish(header);
        });
    }
  }
  async function confirmSubmission(view: SessionView, messageId: string) {
    const pending = view.uncertain;
    if (
      disposed ||
      view.disposed ||
      !view.sessionId ||
      sessionViews.get(view.sessionId) !== view ||
      pending?.id !== messageId
    )
      return;
    await finishSubmission(view, pending);
  }
  subscriptions.metadata = installMetadata;
  const earlyReads = new Set<string>();
  subscriptions.opened = (sessionId) => {
    const content = facts.content(sessionId);
    if (!content.sessionScope) content.observe();
    if (facts.sessions.get(sessionId)?.selected_branch_id) {
      earlyReads.add(sessionId);
      refreshQueue(sessionId);
      void historyReader.invalidate(sessionId);
    }
  };
  subscriptions.released = (sessionId, cache) => {
    earlyReads.delete(sessionId);
    facts.releaseObservation(sessionId, cache);
    const view = sessionViews.get(sessionId);
    if (view) view.loaded = facts.existingContent(sessionId)?.historyRecovering() ?? false;
  };
  subscriptions.ready = (sessionId) => {
    if (earlyReads.delete(sessionId)) return;
    refreshQueue(sessionId);
    void historyReader.invalidate(sessionId);
  };
  subscriptions.interrupted = (sessionId) => {
    earlyReads.delete(sessionId);
    facts.releaseObservation(sessionId, true);
    publishConversation(sessionId);
  };
  facts.trimmed = (sessionId) => {
    const view = sessionViews.get(sessionId);
    if (view && !subscriptions.identity(sessionId) && !facts.existingContent(sessionId)?.historyRecovering())
      view.loaded = false;
    publishConversation(sessionId);
    publish(queue);
  };
  subscriptions.detailError = report;
  subscriptions.change = change;
  subscriptions.selectedBranch = (sessionId) => facts.sessions.get(sessionId)?.selected_branch_id;
  subscriptions.targetBranchScope = (sessionId) => facts.content(sessionId).branchScope;
  subscriptions.processVersion = (sessionId, turnId) =>
    facts.content(sessionId).timelineVersions.get(turnId) ?? 0;
  subscriptions.processStamp = (sessionId) => facts.content(sessionId).processStamp();
  subscriptions.timelinePage = (sessionId, branchId, page, stamp) => {
    facts.content(sessionId).installTimeline(branchId, page, stamp);
    publishConversation(sessionId);
    requestAnimationFrame(() => facts.existingContent(sessionId)?.trim());
  };
  subscriptions.groupPage = (sessionId, branchId, page, stamp) => {
    facts.content(sessionId).installGroup(branchId, page, stamp);
    publishConversation(sessionId);
    requestAnimationFrame(() => facts.existingContent(sessionId)?.trim());
  };
  async function watchProject(id: string) {
    let observation = projectSubscriptions.get(id);
    if (!observation) {
      observation = subscriptions.retain({ kind: 'project', project_id: id });
      projectSubscriptions.set(id, observation);
    }
    await observation.ready;
  }
  function saveDraft(view: SessionView | null): Promise<void> {
    if (!view || view.disposed) return Promise.resolve();
    dirtyDrafts.delete(view);
    return saveInput(view).catch((error) => {
      if (!view.disposed) dirtyDrafts.add(view);
      throw error;
    });
  }
  function saveDrafts() {
    clearTimeout(draftTimer);
    draftTimer = undefined;
    return Promise.all([...dirtyDrafts].map(saveDraft)).then(() => {});
  }
  const saveDraftsInBackground = () => {
    void saveDrafts().catch(report);
  };
  function botRoot(id: string) {
    const rootId = facts.sessions.get(id)?.root_id ?? id;
    const externalOwner = externalBotOwners.get(rootId);
    if (externalOwner) return externalOwner;
    if (
      facts.sessions.get(rootId)?.bot_enabled != null ||
      (ui.surface.kind === 'bots' && ui.surface.rootId === rootId)
    )
      return rootId;
    return undefined;
  }

  function selectView(view: SessionView, rootId?: string) {
    if (ui.opened && dirtyDrafts.has(ui.opened)) void saveDraft(ui.opened).catch(report);
    ui.surface = rootId ? { kind: 'bots', rootId } : { kind: 'session' };
    ui.opened = view;
    resetNotice();
    publish(header, projects, conversation);
    closeContextMenu(false);
    closeDrawer(false);
    // Navigation must update the controlled input before the next input event.
    flush();
  }

  function setPath(path: string, replace = false) {
    if (navigation.path() !== path) navigation.navigate(path, replace);
  }

  function previewPath(preview: BoardPreview) {
    return preview.kind === 'project' || (preview.kind === 'missing' && preview.project)
      ? boardProjectPath(preview.id)
      : boardPath(preview.kind === 'closed' ? undefined : preview.id);
  }

  function currentPath() {
    const surface = ui.surface;
    if (surface.kind === 'board') return previewPath(surface.preview);
    const view = ui.opened;
    if (!view) {
      if (surface.kind === 'bots') return botsPath();
      return surface.route ? sessionPath(surface.route.id) : '/';
    }
    return view.sessionId === null ? projectPath(view.projectId) : sessionPath(view.sessionId);
  }

  function beginSelection() {
    sessionRouteLookup?.abort();
    sessionRouteLookup = undefined;
    selectionObservation?.release();
    selectionObservation = undefined;
    return ++selectionVersion;
  }

  function observeSelection(id: string) {
    const scope = { kind: 'session' as const, session_id: id };
    const observation = subscriptions.retain(scope);
    selectionObservation = observation;
    return {
      ready: observation.ready,
      projects: () => observation.projects,
      release: () => {
        if (selectionObservation === observation) selectionObservation = undefined;
        observation.release();
      },
    };
  }

  function clearView() {
    beginSelection();
    if (!ui.opened && ui.surface.kind === 'session' && !ui.surface.route) return;
    void saveDraft(ui.opened).catch(report);
    ui.surface = { kind: 'session' };
    ui.opened = null;
    publish(header, projects, conversation);
    flush();
  }

  function showSessionRoute(kind: SessionRouteStatus['kind'], id: string) {
    if (ui.surface.kind !== 'session' || ui.opened) closeDrawer(false);
    void saveDraft(ui.opened).catch(report);
    ui.surface = { kind: 'session', route: { kind, id } };
    ui.opened = null;
    resetNotice();
    publish(header, projects, conversation);
    flush();
  }

  async function openSession(project: Project, id: string, replace = false, knownBotRoot?: string) {
    const version = beginSelection();
    const observation = observeSelection(id);
    // The pane owns read errors after handoff; preparation and history need not wait for each other.
    void observation.ready.catch(() => {});
    try {
      const view = await visitSession(id, project);
      if (disposed || version !== selectionVersion || view.disposed) return;
      view.loaded = historyReader.loaded(id) || (view.content?.historyRecovering() ?? false);
      const rootId = knownBotRoot ?? botRoot(id);
      selectView(view, rootId);
      setPath(sessionPath(id), replace);
      if (!rootId) writePreference('ash.last-session', JSON.stringify({ id }));
    } catch (error) {
      if (disposed || version !== selectionVersion) return;
      setPath(currentPath(), true);
      report(error);
    } finally {
      observation.release();
    }
  }

  async function openProject(project: Project, replace = false) {
    const version = beginSelection();
    try {
      const view = await visitProject(project);
      if (disposed || version !== selectionVersion || view.disposed) return;
      selectView(view);
      setPath(projectPath(project.id), replace);
      writePreference('ash.last-project', project.id);
      writePreference('ash.last-session', null);
      requestPaneFocus('primary', view.key);
      publish(header);
    } catch (error) {
      if (!disposed && version === selectionVersion) report(error);
    }
  }

  async function openBoard(target: BoardPreview) {
    const version = beginSelection();
    const current = () => !disposed && version === selectionVersion;
    const previous = previewView();
    const targetPath = previewPath(target);
    if (
      ui.surface.kind !== 'board' ||
      (navigation.path() === targetPath && previewPath(ui.surface.preview) !== targetPath)
    ) {
      // History has already changed the URL; the old pane must stop accepting input now.
      closeDrawer(false);
      ui.surface = { kind: 'board', preview: target };
      publish(header, projects, conversation);
      flush();
    }
    let observation: ReturnType<typeof observeSelection> | undefined;
    try {
      const view = await (async () => {
        switch (target.kind) {
          case 'closed':
          case 'missing':
            return null;
          case 'project': {
            if (!projectRegistry.has(target.id) && !rpc.connected) throw new RpcError('连接尚未就绪');
            if (!projectRegistry.has(target.id)) await globalObservation?.ready;
            const project = projectRegistry.get(target.id);
            return current() && project && !project.archived ? visitProject(project) : null;
          }
          case 'session': {
            const cached = sessionViews.get(target.id);
            observation = observeSelection(target.id);
            void observation.ready.catch(() => {});
            if (cached) return cached;
            let session = facts.sessions.get(target.id);
            let project = session && projectRegistry.get(session.project_id);
            if (!project) {
              if (!rpc.connected) throw new RpcError('连接尚未就绪');
              try {
                await observation.ready;
              } catch (error) {
                if (isMissingSession(error)) return null;
                throw error;
              }
              if (!current()) return null;
              session = facts.sessions.get(target.id);
              project = observation.projects()?.find(({ id }) => id === session?.project_id);
            }
            if (!session || session.archived || !project || project.archived) return null;
            const view = await visitSession(target.id, project);
            view.loaded = historyReader.loaded(target.id) || (view.content?.historyRecovering() ?? false);
            return view;
          }
        }
      })();
      if (!current() || view?.disposed) return null;
      const preview: BoardPreview =
        !view && (target.kind === 'session' || target.kind === 'project')
          ? { kind: 'missing', id: target.id, project: target.kind === 'project' }
          : target;
      const path = previewPath(preview);
      // Router replay of the same target must not undo an explicitly opened drawer.
      if (ui.surface.kind !== 'board' || previewPath(ui.surface.preview) !== path) closeDrawer(false);
      const selecting = view && previous !== view;
      // After async preparation this no longer runs inside the router effect's batch.
      // Retire the primary-only tab host before it can normalize the board conversation back to info.
      batch(() => {
        ui.surface = { kind: 'board', preview };
        if (selecting) view.workspace.select('conversation');
        writePreference('ash.last-board', path);
        resetNotice();
        publish(header, projects, conversation);
        closeContextMenu(false);
        flush();
      });
      setPath(path);
      return view;
    } catch (error) {
      if (
        current() &&
        navigation.path() === previewPath(target) &&
        (target.kind === 'project' || target.kind === 'session')
      ) {
        ui.surface = {
          kind: 'board',
          preview: { kind: 'missing', id: target.id, project: target.kind === 'project', failed: true },
        };
        publish(header, projects, conversation);
        flush();
      } else if (current()) report(error);
      return null;
    } finally {
      observation?.release();
    }
  }

  async function newSession(project: Project) {
    if (ui.surface.kind !== 'board') {
      await openProject(project);
      return;
    }
    const view = await openBoard({ kind: 'project', id: project.id });
    if (view) {
      view.workspace.select('conversation');
      revealRight();
      requestPaneFocus('preview', view.key);
      publish(header);
    }
  }

  async function openSessionRoute(id: string, version: number, fromHome = false) {
    const lookup = new AbortController();
    sessionRouteLookup = lookup;
    const observation = observeSelection(id);
    void observation.ready.catch(() => {});
    const current = () => !disposed && version === selectionVersion;
    showSessionRoute('loading', id);
    try {
      if (!rpc.connected) throw new RpcError('连接尚未就绪');
      await observation.ready;
      if (!current()) return;
      const session = facts.sessions.get(id);
      if (!session) throw new RpcError('会话不存在', 'NotFound');
      let project = observation.projects()?.find(({ id }) => id === session.project_id);
      let rootId = botRoot(id);
      if (!project) {
        // Hidden Bot workspaces are not listed in the session metadata projects.
        const { signal } = lookup;
        const bot = await loadBotForSession(session.root_id, signal).catch((error: unknown) => {
          if (!(error instanceof ApiError) || error.status !== 404) throw error;
          return loadBot(session.root_id, signal);
        });
        if (!current()) return;
        const external = bot.threads.some((thread) => thread.session_id === session.root_id);
        if (bot.workspace.id !== session.project_id || (!external && bot.session.id !== session.root_id)) {
          showSessionRoute('error', id);
          return;
        }
        if (external) externalBotOwners.set(session.root_id, bot.session.id);
        project = bot.workspace;
        rootId = bot.session.id;
      }
      const view = await visitSession(id, project);
      if (!current() || view.disposed) return;
      view.loaded = historyReader.loaded(id) || (view.content?.historyRecovering() ?? false);
      selectView(view, rootId);
      if (fromHome) setPath(sessionPath(id), true);
      if (!rootId) writePreference('ash.last-session', JSON.stringify({ id }));
    } catch (error) {
      if (!current()) return;
      if (fromHome && isMissingSession(error)) {
        writePreference('ash.last-session', null);
        clearView();
      } else showSessionRoute(isMissingSession(error) ? 'missing' : 'error', id);
    } finally {
      if (sessionRouteLookup === lookup) sessionRouteLookup = undefined;
      observation.release();
    }
  }

  function isMissingSession(error: unknown) {
    return error instanceof RpcError && (error.kind === 'NotFound' || error.kind === 'InvalidParams');
  }

  function sessionUnavailable(id: string) {
    if (disposed) return;
    const path = navigation.path();
    if (ui.surface.kind === 'board') {
      const preview = ui.surface.preview;
      if (preview.kind !== 'session' || preview.id !== id || path !== boardPath(id)) return;
      ui.surface = { kind: 'board', preview: { kind: 'missing', id } };
      publish(header, projects, conversation);
      flush();
    } else if (ui.opened?.sessionId === id && path === sessionPath(id)) {
      showSessionRoute('missing', id);
      writePreference('ash.last-session', null);
    }
  }

  async function resolveRoute(path: string, initial = false) {
    const version = beginSelection();
    const route = parseRoute(path);
    switch (route.kind) {
      case 'home': {
        if (initial) {
          const id = readLastSession();
          if (id) {
            await openSessionRoute(id, version, true);
            return;
          }
          const lastProjectId = readPreference('ash.last-project');
          if (lastProjectId && !projectRegistry.has(lastProjectId)) await globalObservation?.ready;
          if (disposed || version !== selectionVersion) return;
          const lastProject = ui.projects.find((item) => item.id === lastProjectId);
          if (lastProject) {
            await openProject(lastProject, true);
            return;
          }
        }
        clearView();
        return;
      }
      case 'project': {
        if (!projectRegistry.has(route.projectId)) {
          if (!rpc.connected) return;
          await globalObservation?.ready;
        }
        if (disposed || version !== selectionVersion) return;
        const project = projectRegistry.get(route.projectId);
        if (!project) {
          setNotice('找不到该项目。');
          setPath('/', true);
          clearView();
          return;
        }
        if (ui.opened?.sessionId !== null || ui.opened.projectId !== project.id)
          await openProject(project, true);
        else {
          ui.surface = { kind: 'session' };
          publish(header);
          flush();
        }
        return;
      }
      case 'session': {
        const id = route.sessionId;
        if (ui.opened?.sessionId === id) {
          if (ui.surface.kind === 'board') selectView(ui.opened, botRoot(id));
          return;
        }
        const cached = findSessionView(id);
        const session = facts.sessions.get(id);
        const project = (session && projectRegistry.get(session.project_id)) ?? cached?.project;
        if (project) await openSession(project, id, true);
        else await openSessionRoute(id, version);
        return;
      }
      case 'unknown':
        setNotice('页面地址无效。');
        setPath('/', true);
        clearView();
        return;
      case 'board-project': {
        await openBoard({ kind: 'project', id: route.projectId });
        return;
      }
      case 'board': {
        await openBoard(route.previewId ? { kind: 'session', id: route.previewId } : { kind: 'closed' });
        return;
      }
      case 'bots': {
        void saveDraft(ui.opened).catch(report);
        ui.surface = { kind: 'bots' };
        ui.opened = null;
        if (drawer() === 'agents') closeDrawer(false);
        resetNotice();
        publish(header, projects, conversation);
        closeContextMenu(false);
        flush();
        return;
      }
    }
  }

  async function navigate(project: Project, id: string) {
    if (ui.surface.kind !== 'board' && ui.opened?.projectId === project.id && ui.opened.sessionId === id) {
      closeDrawer(false);
      return;
    }
    await openSession(project, id);
  }
  let modelRequest = 0;
  async function loadModels() {
    const request = ++modelRequest;
    const models = await rpc.call<Models>('model/list', { current: null });
    if (disposed || request !== modelRequest) return;
    ui.models = models;
    publish(header);
    return models;
  }
  async function reorderProject(id: string, beforeProjectId: string | null) {
    if (projectOrderBusy() || id === beforeProjectId) return;
    if (!subscriptions.isReady({ kind: 'projects' })) {
      setNotice('项目列表尚未就绪，请连接后重试排序。');
      return;
    }
    const project = projectRegistry.get(id);
    const before = beforeProjectId === null ? null : projectRegistry.get(beforeProjectId);
    if (!project || project.archived || (beforeProjectId !== null && (!before || before.archived))) return;
    const previous = [...projectRegistry.keys()];
    const next = previous.filter((key) => key !== id);
    next.splice(beforeProjectId === null ? next.length : next.indexOf(beforeProjectId), 0, id);
    if (next.every((key, index) => key === previous[index])) return;
    const revision = projectRevision;
    setProjectOrderBusy(true);
    orderProjects(next);
    publish(projects);
    try {
      await rpc.call('project/reorder', { project_id: id, before_project_id: beforeProjectId });
    } catch (error) {
      if (!disposed && revision === projectRevision) {
        orderProjects(previous);
        publish(projects);
      }
      if (!disposed) report(error);
    } finally {
      setProjectOrderBusy(false);
    }
  }

  function lockSessions(ids: readonly string[]) {
    if (ids.some(directoryMutationBlocked)) return;
    for (const id of ids) sessionMutations.add(id);
    return () => {
      for (const id of ids) sessionMutations.delete(id);
    };
  }

  async function selectModel(model: string, origin: PaneOrigin) {
    const owner = origin.view;
    const session = owner.sessionId ? facts.sessions.get(owner.sessionId) : null;
    if (!modelReady(owner, session)) return;
    const ticket = {};
    const sessionId = session?.id;
    const revision = session?.revision;
    const previousDraftModel = owner.draftModel;
    owner.inflight.model = ticket;
    publish(header);
    try {
      if (sessionId && revision)
        await rpc.call('session/setModel', {
          session_id: sessionId,
          model,
          expected_revision: revision,
        });
      else if (owner.sessionId === null) {
        owner.draftModel = model;
        await saveDraft(owner);
      }
    } catch (error) {
      if (owner.sessionId === null && owner.draftModel === model) owner.draftModel = previousDraftModel;
      if (owner.inflight.model === ticket && paneShows(origin.paneId, owner)) report(error);
    } finally {
      if (owner.inflight.model === ticket) owner.inflight.model = null;
      publish(header);
    }
  }

  function showCreatedSession(view: SessionView, id: string) {
    const preview = boardPreview();
    const board =
      preview.kind === 'project' &&
      preview.id === view.projectId &&
      navigation.path() === boardProjectPath(view.projectId) &&
      (!previewView() || previewView() === view);
    if (board) {
      ui.surface = { kind: 'board', preview: { kind: 'session', id } };
      view.workspace.select('conversation');
      writePreference('ash.last-board', boardPath(id));
    } else {
      if (
        ui.surface.kind !== 'session' ||
        ui.opened !== view ||
        navigation.path() !== projectPath(view.projectId)
      )
        return;
      ui.opened = view;
    }
    writePreference('ash.last-session', JSON.stringify({ id }));
    publish(header, projects, conversation);
    flush();
    setPath(board ? boardPath(id) : sessionPath(id), true);
  }

  async function submit(event: SubmitEvent, origin: PaneOrigin) {
    const owner = origin.view;
    event.preventDefault();
    const projectId = owner.projectId;
    let sessionId = owner.sessionId;
    const creation = owner.target();
    const pendingStart = creation.kind === 'creating' ? creation.request : null;
    // Only a new session needs a listed project; an existing Bot has a hidden workspace.
    if (
      isExternalBotSession(sessionId) ||
      !!owner.legacyCreation() ||
      !sendReady(owner, sessionId ? facts.sessions.get(sessionId) : null) ||
      (sessionId === null && !projectRegistry.has(projectId)) ||
      (!pendingStart &&
        !owner.uncertain &&
        !owner.composer.message.trim() &&
        !owner.composer.attachments.length)
    )
      return;
    const text = owner.uncertain?.text ?? owner.composer.message;
    const input: Input =
      owner.uncertain?.input ?? messageInput(owner.composer.message, owner.composer.attachments);
    let messageId: string | null = null;
    let arrivalId: string | undefined;
    const ticket = {};
    owner.inflight.send = ticket;
    const reading = paneShows(origin.paneId, owner) ? readingFor(origin.paneId, owner.key) : undefined;
    const markArrival = (id: string) => {
      if (reading && paneShows(origin.paneId, owner)) reading.sentInput = arrivalId = id;
    };
    const wasFollowing = !!reading?.following;
    const scrollTop = reading?.scrollTop ?? 0;
    if (reading) reading.following = true;
    publish(header);
    try {
      if (sessionId === null && (creation.kind === 'project' || pendingStart)) {
        const model = pendingStart?.model ?? owner.draftModel ?? ui.models?.current;
        if (!model) throw new Error('模型尚未加载，请稍后重试。');
        const request = pendingStart ?? {
          session_id: newId(),
          project_id: projectId,
          model,
          input_item_id: newId(),
          input,
        };
        if (!pendingStart) await saveStart(owner, request);
        if (disposed || owner.disposed) return;
        sessionId = request.session_id;
        if (!pendingStart) owner.setTarget({ kind: 'creating', request: owner.recovery.create!.value! });
        await rpc.call('session/start', request);
        if (disposed || owner.disposed || owner.inflight.send !== ticket) return;
        const view = await finishStart(owner, request);
        // If the destination was opened independently, the project now owns its next draft.
        if (view === owner && !disposed && !view.disposed) {
          if (!pendingStart && paneShows(origin.paneId, owner))
            readingFor(origin.paneId, view.key).sentInput = request.input_item_id;
          showCreatedSession(view, sessionId);
        }
        return;
      }
      if (sessionId === null || owner.disposed) return;
      const uncertain = owner.uncertain;
      messageId = uncertain?.session === sessionId && uncertain.text === text ? uncertain.id : newId();
      const branch = uncertain?.branch ?? facts.sessions.get(sessionId)?.selected_branch_id;
      if (!branch) throw new Error('分支尚未就绪，请刷新后重试。');
      const mode = uncertain ? uncertain.mode : 'followup';
      if (uncertain) await saveDraft(owner);
      else {
        dirtyDrafts.delete(owner);
        try {
          await saveSubmission(owner, { id: messageId, session: sessionId, branch, text, input, mode });
        } catch (error) {
          if (!owner.disposed) dirtyDrafts.add(owner);
          throw error;
        }
      }
      if (disposed || owner.disposed || owner.inflight.send !== ticket) return;
      // The selected branch may have changed while the submission identity was persisted.
      if (
        !sendReady(owner, facts.sessions.get(sessionId), ticket) ||
        facts.sessions.get(sessionId)?.selected_branch_id !== branch
      ) {
        const saved = owner.recovery.uncertain?.value;
        if (!uncertain && saved?.id === messageId) await clearOperation(owner, 'uncertain', saved);
        throw new Error('分支已变化，请确认目标后重试。');
      }
      if (!uncertain) markArrival(messageId);
      await rpc.call('session/send', {
        branch_id: branch,
        input_item_id: messageId,
        input,
        mode,
      });
      await confirmSubmission(owner, messageId);
    } catch (error) {
      if (owner.inflight.send !== ticket) return;
      if (reading && reading.sentInput === arrivalId) reading.sentInput = undefined;
      const rejected = error instanceof RpcError && error.kind !== 'OutcomeUnknown';
      if (rejected) {
        try {
          const target = owner.target();
          if (
            target.kind === 'creating' &&
            target.request.session_id === sessionId &&
            owner.recovery.create?.value === target.request
          ) {
            await clearOperation(owner, 'create', target.request);
            if (owner.target() === target) owner.setTarget({ kind: 'project' });
          }
          const pending = owner.uncertain;
          if (pending?.id === messageId) {
            await clearOperation(owner, 'uncertain', pending);
          }
        } catch (storageError) {
          report(storageError);
        }
      }
      if (
        reading &&
        !wasFollowing &&
        reading.scrollTop === scrollTop &&
        !(error instanceof RpcError && error.kind === 'OutcomeUnknown')
      )
        reading.following = false;
      if (paneShows(origin.paneId, owner)) report(error);
    } finally {
      if (owner.inflight.send === ticket) owner.inflight.send = null;
      confirmInput();
      publish(header);
    }
  }

  async function duplicateSession(source: string) {
    const path = currentPath();
    const stillSelected = () => currentPath() === path && navigation.path() === path;
    const unlock = lockSessions([source]);
    if (!unlock) return;
    let sourceView: SessionView | undefined;
    let destination: { project: Project; id: string } | undefined;
    publish(header);
    try {
      const session = facts.sessions.get(source);
      const project = session && projectRegistry.get(session.project_id);
      if (!project) throw new Error('会话已删除。');
      sourceView = await visitSession(source, project);
      const request = await saveOperation(
        sourceView,
        'copy',
        sourceView.pendingCopy ?? {
          source_session_id: source,
          session_id: newId(),
        },
      );
      await rpc.call('session/copy', request);
      await clearOperation(sourceView, 'copy', request);
      destination = { project, id: request.session_id };
    } catch (error) {
      if (error instanceof RpcError && error.kind !== 'OutcomeUnknown' && sourceView?.pendingCopy) {
        const pending = sourceView.pendingCopy;
        try {
          await clearOperation(sourceView, 'copy', pending);
        } catch (storageError) {
          report(storageError);
        }
      }
      if (stillSelected()) report(error);
    } finally {
      unlock();
      publish(header);
    }
    if (destination && !disposed && stillSelected()) {
      await navigate(destination.project, destination.id);
    }
  }

  async function branch(intent: BranchIntent, origin: PaneOrigin) {
    const { action } = intent;
    const owner = origin.view;
    const session = owner.sessionId ? facts.sessions.get(owner.sessionId) : undefined;
    if (!session || isExternalBotSession(session.id) || !branchReady(owner, session)) return;
    const revision = session.revision;
    const sessionId = session.id;
    const ticket = beginAction(owner, action);
    if (!ticket) return;
    publish(header);
    try {
      const saved = owner.pendingBranch;
      if (
        !saved &&
        intent.action === 'fork' &&
        intent.cursor.kind === 'end_of_turn' &&
        owner.content?.turns.get(intent.cursor.turn_id)?.state.kind === 'running'
      )
        throw new Error('运行中的任务只能按已确认的步骤创建分支。');
      if (saved && !matchesBranch(saved, intent)) throw new Error('请先确认上次分支操作的结果。');
      const request = await saveOperation(
        owner,
        'branch',
        saved ?? newBranchRequest(intent, sessionId, revision),
      );
      const result = await rpc.call<BranchChange>(
        request.action === 'select' ? 'branch/select' : `session/${request.action}`,
        request.params,
      );
      const current = facts.sessions.get(sessionId);
      if (disposed || findSessionView(sessionId) !== owner || !current) return;
      const returned = result.session;
      if (returned.id !== sessionId || result.branches.some((branch) => branch.session_id !== sessionId))
        throw new Error('分支操作响应目标错误');
      // The observation may already have advanced beyond the command's result.
      const observed =
        current.selected_branch_id === request.params.branch_id &&
        owner.content?.branches.has(request.params.branch_id);
      if (!observed && BigInt(returned.revision) >= BigInt(current.revision))
        installMetadata({
          scope: { kind: 'session', session_id: sessionId },
          projects: [],
          sessions: [returned],
          branches: result.branches,
        });
      if (
        request.action !== 'edit' &&
        paneShows(origin.paneId, owner) &&
        facts.sessions.get(sessionId)?.selected_branch_id === request.params.branch_id
      )
        readingFor(origin.paneId, owner.key).following = true;
      await finishBranch(owner, request, result.draft);
      if (result.draft && paneShows(origin.paneId, owner)) requestPaneFocus(origin.paneId, owner.key, true);
    } catch (error) {
      if (error instanceof RpcError && error.kind !== 'OutcomeUnknown' && owner.pendingBranch) {
        const pending = owner.pendingBranch;
        try {
          await clearOperation(owner, 'branch', pending);
        } catch (storageError) {
          report(storageError);
        }
      }
      if (paneShows(origin.paneId, owner)) report(error);
    } finally {
      endAction(owner, ticket);
      publish(header);
    }
  }

  async function setSessionArchived(id: string, archived: boolean) {
    const opened = ui.opened;
    const view = facts.sessions.get(id);
    if (!view) return;
    const unlock = lockSessions([id]);
    if (!unlock) return;
    publish(header, projects);
    try {
      await rpc.call('session/setArchived', {
        session_id: id,
        archived,
        expected_revision: view.revision,
      });
      const project = projectRegistry.get(view.project_id);
      if (!archived && project?.archived)
        await rpc.call('project/create', { directory: project.directory, name: project.name });
    } catch (error) {
      if (ui.opened === opened) report(error);
    } finally {
      unlock();
      publish(header, projects);
    }
  }

  async function archiveSessions(batch: ArchiveBatch) {
    const unlock = lockSessions(batch.sessions.map(({ session_id }) => session_id));
    if (!unlock) throw new Error('部分会话正在执行其他操作，请稍后重试。');
    publish(header);
    try {
      await rpc.call('session/archiveBatch', batch);
    } finally {
      unlock();
      publish(header);
    }
  }

  async function deleteSession(id: string) {
    const view = facts.sessions.get(id);
    if (!view) throw new Error('会话已删除。');
    const unlock = lockSessions([id]);
    if (!unlock) throw new Error('此会话正在执行其他操作，请稍后重试。');
    publish(header, projects);
    try {
      await rpc.call('session/delete', { session_id: id, expected_revision: view.revision });
      if (facts.sessionPresence(id) !== 'deleted') change({ kind: 'session_deleted', session_id: id });
    } finally {
      unlock();
      publish(header, projects);
    }
  }

  async function sessionAction(action: 'cancel' | 'compact', origin: PaneOrigin) {
    const owner = origin.view;
    const session = owner.sessionId ? facts.sessions.get(owner.sessionId) : undefined;
    if (!session) return;
    const active = cancellableTurn(owner, session);
    if (action === 'cancel' ? !active : !compactReady(owner, session)) return;
    const sessionId = session.id;
    const revision = session.revision;
    const ticket = beginAction(owner, action, action === 'cancel');
    if (!ticket) return;
    publish(header);
    try {
      if (action === 'cancel') {
        if (active) await rpc.call('session/cancel', { session_id: sessionId, turn_id: active });
      } else {
        await rpc.call('session/compact', { session_id: sessionId, expected_revision: revision });
      }
    } catch (error) {
      if (paneShows(origin.paneId, owner)) report(error);
    } finally {
      endAction(owner, ticket);
      publish(header);
    }
  }

  let globalObservation: ReturnType<typeof subscriptions.retain> | null = null;
  let startup = 0;
  async function loadSidebar(epoch: number) {
    await globalObservation?.ready;
    if (disposed || epoch !== startup || !rpc.connected) return;
    await subscriptions.restore('projects').catch(report);
    // Restore project observations sequentially to keep unrelated reads out of the foreground queue.
    for (const project of projectRegistry.values()) {
      if (disposed || epoch !== startup || !rpc.connected) return;
      await watchProject(project.id).catch(report);
    }
  }

  function cancelReconnect() {
    if (reconnect === null) return;
    clearTimeout(reconnect);
    reconnect = null;
  }
  async function start() {
    if (disposed || starting) return;
    cancelReconnect();
    const epoch = ++startup;
    starting = true;
    subscriptions.reset();
    publish(header, conversation);
    try {
      const previousInstance = rpc.instanceId;
      await rpc.connect();
      if (previousInstance && previousInstance !== rpc.instanceId) {
        facts.resetInstance();
        publish(projects, agents);
      }
      if (disposed) return;
      if (!globalObservation) globalObservation = subscriptions.retain({ kind: 'projects' });
      const reconnecting = hydrated;
      hydrated = true;
      resetNotice();
      const route = resolveRoute(navigation.path(), initialRoute);
      void globalObservation.ready.catch(report);
      void loadModels().catch(report);
      await route;
      if (reconnecting && rpc.connected) await subscriptions.restore('sessions', sessionUnavailable);
      if (!rpc.connected) return;
      void loadSidebar(epoch).catch(report);
      initialRoute = false;
      restoreTerminals();
      attempts = 0;
      publish(header, conversation);
    } catch (error) {
      report(error);
      recover();
    } finally {
      starting = false;
      if (!rpc.connected) recover();
      document.querySelector('.app-shell')?.setAttribute('aria-busy', 'false');
    }
  }
  function recover() {
    publish(header, conversation);
    if (disposed || reconnect !== null) return;
    if (rpc.terminalError) {
      setNotice(rpc.terminalError.message);
      return;
    }
    if (attempts >= 3) {
      setNotice('连接已断开，请刷新状态重连。草稿已保留。');
      return;
    }
    reconnect = setTimeout(
      () => {
        reconnect = null;
        void start();
      },
      1000 * 2 ** attempts++,
    );
  }
  rpc.onDisconnect = () => {
    startup++;
    subscriptions.reset();
    recover();
  };
  const visibility = () => {
    if (document.hidden) saveDraftsInBackground();
    else if (!rpc.connected && !rpc.terminalError) {
      attempts = 0;
      void start();
    }
  };
  const notificationClick = (event: MessageEvent) => {
    if (event.data?.type !== 'ash:open-session' || typeof event.data.sessionId !== 'string') return;
    setPath(sessionPath(event.data.sessionId));
  };
  navigator.serviceWorker?.addEventListener('message', notificationClick);
  document.addEventListener('visibilitychange', visibility);
  window.addEventListener('pagehide', saveDraftsInBackground);
  bindActions({
    history: historyReader,
    duplicateSession,
    branch: (action, target, origin) =>
      branch(
        action === 'fork'
          ? { action, target, cursor: { kind: 'end_of_turn', turn_id: target } }
          : { action, target },
        origin,
      ),
    forkAt: (cursor, origin) => branch({ action: 'fork', target: cursor.turn_id, cursor }, origin),
    confirmBranch: async (origin) => {
      const pending = origin.view.pendingBranch;
      if (!pending) return;
      await branch(
        pending.action === 'fork'
          ? { action: 'fork', target: pending.target, cursor: pending.params.after_cursor }
          : pending,
        origin,
      );
    },
    confirmCopy: async (origin) => {
      const pending = origin.view.pendingCopy;
      if (pending) await duplicateSession(pending.source_session_id);
    },
    renameSession: async (id, title) => {
      const view = facts.sessions.get(id);
      if (!view) throw new Error('会话已删除。');
      const unlock = lockSessions([id]);
      if (!unlock) throw new Error('此会话正在执行其他操作，请稍后重试。');
      publish(header);
      try {
        await rpc.call('session/rename', { session_id: id, title, expected_revision: view.revision });
      } finally {
        unlock();
        publish(header);
      }
    },
    setSessionArchived,
    archiveSessions,
    deleteSession,
    navigate,
    openBot: (project, id, botId = id) => {
      if (id !== botId) externalBotOwners.set(id, botId);
      if (ui.surface.kind === 'bots' && ui.opened?.sessionId === id) closeDrawer(false);
      else void openSession(project, id, false, botId);
    },
    openProject: newSession,
    selectModel,
    refreshModels: () =>
      loadModels().catch((error) => {
        report(error);
        return undefined;
      }),
    reorderProject,
    submit,
    sessionAction,
    copyText,
    addProject: async (project) => {
      projectRegistry.set(project.id, project);
      await watchProject(project.id);
      await newSession(project);
    },
    removeProject: (directory) => {
      const project = ui.projects.find((item) => item.directory === directory);
      if (!project) return;
      void rpc.call('project/remove', { project_id: project.id }).catch(report);
      if (ui.opened?.projectId === project.id) {
        clearView();
        setPath('/', true);
      }
    },
    refresh: async () => {
      attempts = 0;
      await start();
    },
    draftChanged: (view) => {
      dirtyDrafts.add(view);
      clearTimeout(draftTimer);
      draftTimer = setTimeout(saveDraftsInBackground, 200);
    },
    retrySessionRoute: () => {
      const status = ui.surface.kind === 'session' ? ui.surface.route : undefined;
      if (status?.kind === 'error')
        void openSessionRoute(status.id, beginSelection(), navigation.path() === '/');
    },
    sessionUnavailable,
    showBoard: () => {
      const saved = readPreference('ash.last-board');
      const route = saved ? parseRoute(saved) : null;
      setPath(saved && (route?.kind === 'board' || route?.kind === 'board-project') ? saved : boardPath());
    },
    showBots: () => {
      if (ui.surface.kind !== 'bots') setPath(botsPath());
    },
    showSessions: () => {
      const id = readLastSession() ?? (ui.surface.kind !== 'bots' ? ui.opened?.sessionId : null);
      if (id) setPath(sessionPath(id));
      else if (ui.opened?.sessionId === null) setPath(projectPath(ui.opened.projectId));
      else {
        const project = ui.projects.find((item) => item.id === readPreference('ash.last-project'));
        setPath(project ? projectPath(project.id) : '/');
      }
    },
    previewSession: async (id) => {
      const view = await openBoard({ kind: 'session', id });
      if (view) {
        view.workspace.select('conversation');
        revealRight();
      }
      return view;
    },
    filterBoard: (patch) => {
      const next = { ...boardFilters(), ...patch };
      saveBoardFilters(next);
      publish(header, projects);
      flush();
    },
  });
  void start();
  return {
    routeChanged: (path: string) => {
      if (hydrated) void resolveRoute(path).catch(report);
    },
    dispose: () => {
      disposed = true;
      beginSelection();
      if (recoveryEvents.onError === reportRecovery) recoveryEvents.onError = () => {};
      saveDraftsInBackground();
      void saveDraft(ui.opened).catch(report);
      cancelReconnect();
      if (frame !== null) cancelAnimationFrame(frame);
      globalObservation?.release();
      for (const observation of projectSubscriptions.values()) observation.release();
      subscriptions.reset('dispose');
      externalBotOwners.clear();
      rpc.disconnect();
      document.removeEventListener('visibilitychange', visibility);
      window.removeEventListener('pagehide', saveDraftsInBackground);
      navigator.serviceWorker?.removeEventListener('message', notificationClick);
    },
  };
}

/** Runs a session mutation for the pane that started it; stale failures stay quiet. */
export async function mutateSession(method: string, params: object, origin: PaneOrigin): Promise<boolean> {
  if (isExternalBotSession(origin.view.sessionId)) return false;
  try {
    await rpc.call(method, params);
    return true;
  } catch (error) {
    if (paneShows(origin.paneId, origin.view))
      setNotice(error instanceof Error ? error.message : String(error));
    return false;
  }
}
