import { v4 as newId } from 'uuid';
import { restoreTerminals } from './terminal-state';
import { batch } from 'solid-js';
import { readPreference, writePreference } from './preferences';
import { recoveryEvents } from './recovery';
import {
  beginAction,
  completeSession,
  findSessionView,
  forgetSessionInput,
  clearOperation,
  saveOperation,
  finishSubmission,
  finishBranch,
  saveInput,
  visitProject,
  endAction,
  messageInput,
  sessionViews,
  visitSession,
} from './session-view';
import type { BranchAction, SessionView } from './session-view';
import {
  forgetReadings,
  readingFor,
  requestPaneFocus,
  boardFilters,
  saveBoardFilters,
  stopFollowing,
} from './pane-state';
import { viewReady } from './pane-target';
import type { PaneOrigin } from './actions';
import { rpc, RpcError } from './rpc';
import { subscriptions } from './subscriptions';
import { bindActions } from './actions';
import { revealRight } from './layout';
import {
  facts,
  ui,
  projectRegistry,
  projectOrderBusy,
  setProjectOrderBusy,
  orderProjects,
  projects,
  header,
  conversation,
  queue,
  agents,
  messages,
  observeView,
  unread,
  openedSessionId,
  sessionWatched,
  boardPreview,
  interactionLocked,
  paneShows,
  type BoardPreview,
} from './store';
import { copyText } from './clipboard';
import { forgetAgent } from './sidebar-state';
import { toolDetails } from './tool-details';
import { setNotice, closeDrawer } from './overlays';
import { closeContextMenu } from './components/context-menu';
import type { Project, Models, BranchChange, Input } from './protocol';
import type { Change, Snapshot } from './protocol';
import { parseRoute, projectPath, sessionPath, boardPath, boardProjectPath, botsPath } from './navigation';
import { notifyCompletion } from './notifications';

type NavigationPort = {
  path: () => string;
  navigate: (path: string, replace: boolean) => void;
};

type Controller = {
  routeChanged: (path: string) => void;
  dispose: () => void;
};

export function initialize(navigation: NavigationPort): Controller {
  let starting = false;
  let disposed = false,
    frame: number | null = null,
    reconnect: ReturnType<typeof setTimeout> | null = null,
    attempts = 0;
  let hydrated = false;
  let selectionVersion = 0;
  let projectSnapshot = 0;
  const checking = new WeakMap<SessionView, object>();
  const projectSubscriptions = new Map<string, ReturnType<typeof subscriptions.retain>>();
  const dirtyDrafts = new Set<SessionView>();
  let draftTimer: ReturnType<typeof setTimeout> | undefined;
  const dirty = new Set<typeof header>();
  function flush() {
    if (disposed) return;
    if (frame !== null) cancelAnimationFrame(frame);
    frame = null;
    const pending = [...dirty];
    dirty.clear();
    batch(() => {
      for (const channel of pending) channel.publish();
    });
  }
  function publish(...selected: [typeof header, ...(typeof header)[]]) {
    if (disposed) return;
    for (const channel of selected) dirty.add(channel);
    if (frame === null) frame = requestAnimationFrame(flush);
  }
  function publishConversation(sessionId: string) {
    if (sessionWatched(sessionId)) publish(header, conversation);
  }
  function publishChange(event: Change) {
    switch (event.kind) {
      case 'message_update':
        if (event.update.state?.role === 'user') {
          publish(queue);
          if (facts.messages.get(event.update.message_id)?.queue?.kind === 'queued') break;
        }
        publishConversation(event.update.session_id);
        break;
      case 'message_baseline':
        if (event.message.role === 'user') {
          publish(queue);
          if (event.message.queue?.kind === 'queued') break;
        }
        publishConversation(event.message.session_id);
        if (
          event.message.origin &&
          event.message.origin.kind !== 'user' &&
          event.message.origin.kind !== 'channel'
        )
          publish(messages);
        break;
      case 'communication':
        publish(messages);
        break;
      case 'queue_changed':
        publish(queue);
        break;
      case 'branch':
        publishConversation(event.branch.session_id);
        break;
      case 'session_deleted':
        publish(projects, agents, queue, messages);
        break;
      case 'session':
        publish(projects, agents, queue, messages);
        publishConversation(event.view.id);
        break;
      case 'project':
        publish(projects, header);
        break;
    }
  }
  function install(snapshot: Snapshot) {
    if (snapshot.scope.kind === 'projects') {
      projectSnapshot++;
      projectRegistry.clear();
      for (const project of snapshot.projects) projectRegistry.set(project.id, project);
    }
    const known = [...facts.sessions.values()];
    for (const session of snapshot.sessions) void notifyCompletion(facts.sessions.get(session.id), session);
    facts.install(snapshot);
    if (snapshot.scope.kind === 'session') {
      const view = sessionViews.get(snapshot.scope.session_id);
      if (view) view.loaded = true;
    }
    for (const session of known)
      if (!facts.sessions.has(session.id)) forgetSession(session.id, session.project_id);
    confirmInput();
    publish(projects);
    if (snapshot.scope.kind === 'projects') publish(header);
    else {
      publish(agents, messages, queue);
      for (const session of snapshot.sessions) publishConversation(session.id);
    }
  }
  function forgetSession(id: string, projectId?: string) {
    publishConversation(id);
    const view = findSessionView(id);
    const project = view?.projectId ?? projectId;
    if (project) forgetAgent(project, id);
    const inputKey = view?.key ?? (project ? `${project}/${id}` : null);
    if (inputKey) forgetReadings(inputKey);
    if (view) dirtyDrafts.delete(view);
    void forgetSessionInput(id, project).catch(report);
    subscriptions.forgetSession(id);
    unread.delete(id);
    sessionViews.delete(id);
    if (ui.opened === view) {
      ui.opened = null;
      publish(header, conversation);
      if (ui.surface.kind !== 'board') setPath('/', true);
      writePreference('ash.last-session', null);
    }
    const preview = boardPreview();
    if ((preview.kind === 'session' || preview.kind === 'missing') && preview.id === id) {
      ui.surface = { kind: 'board', preview: { kind: 'missing', id } };
    }
  }
  function change(event: Change) {
    if (event.kind === 'project') {
      projectRegistry.set(event.project.id, event.project);
      if (!projectSubscriptions.has(event.project.id)) void watchProject(event.project.id).catch(report);
    }
    if (event.kind === 'session') {
      observeView(event.view);
      void notifyCompletion(facts.sessions.get(event.view.id), event.view);
    }
    const deleted = event.kind === 'session_deleted' ? facts.sessions.get(event.session_id) : null;
    facts.apply(event);
    if (
      event.kind === 'message_baseline' ||
      (event.kind === 'message_update' &&
        event.update.state?.role !== 'user' &&
        event.update.state?.execution.kind === 'finished')
    )
      requestAnimationFrame(() => facts.trim());
    if (event.kind === 'queue_changed') {
      const branch = facts.sessions.get(event.session_id)?.selected_branch_id;
      if (branch && subscriptions.isReady({ kind: 'session', session_id: event.session_id }))
        void subscriptions.queue(event.session_id, branch, null).catch(report);
    }
    if (event.kind === 'session_deleted') forgetSession(event.session_id, deleted?.project_id);
    confirmInput();
    publishChange(event);
  }
  const report = (error: unknown) => setNotice(error instanceof Error ? error.message : String(error));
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
      const message = facts.messages.get(pending.id);
      if (
        !message ||
        message.session_id !== pending.session ||
        message.role !== 'user' ||
        message.origin?.kind !== 'user' ||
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
          message_id: pending.id,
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
              if (view.uncertain === pending) view.uncertain = null;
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
  subscriptions.install = install;
  subscriptions.released = (sessionId) => {
    facts.releaseObservation(sessionId);
    facts.trim();
  };
  facts.trimmed = (sessionIds) => {
    for (const sessionId of sessionIds) publishConversation(sessionId);
    publish(queue, messages);
  };
  facts.releaseRange = (sessionId, rangeId) => {
    void subscriptions.releaseRange(sessionId, rangeId).catch(report);
  };
  facts.invalid = (sessionId, messageId) => {
    void subscriptions.detail(sessionId, sessionId, messageId).catch(report);
  };
  subscriptions.change = change;
  subscriptions.page = (sessionId, page) => {
    facts.page(sessionId, page);
    if (page.kind === 'queue') publish(queue);
    else {
      publishConversation(sessionId);
      publish(messages);
    }
    requestAnimationFrame(() => facts.trim());
  };
  async function watchProject(id: string) {
    let observation = projectSubscriptions.get(id);
    if (!observation) {
      observation = subscriptions.retain({ kind: 'project', project_id: id });
      projectSubscriptions.set(id, observation);
    }
    await observation.ready;
  }
  async function waitForSession(id: string) {
    const observation = subscriptions.retain({ kind: 'session', session_id: id });
    try {
      await observation.ready;
    } finally {
      observation.release();
    }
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
  function selectView(view: SessionView) {
    void saveDraft(ui.opened).catch(report);
    ui.surface = { kind: 'session' };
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
    return preview.kind === 'project'
      ? boardProjectPath(preview.id)
      : boardPath(preview.kind === 'closed' ? undefined : preview.id);
  }

  function currentPath() {
    const surface = ui.surface;
    if (surface.kind === 'board') return previewPath(surface.preview);
    if (surface.kind === 'bots') return botsPath();
    const view = ui.opened;
    if (!view) return '/';
    return view.sessionId === null ? projectPath(view.projectId) : sessionPath(view.sessionId);
  }

  function clearView() {
    selectionVersion++;
    if (!ui.opened && ui.surface.kind === 'session') return;
    void saveDraft(ui.opened).catch(report);
    ui.surface = { kind: 'session' };
    ui.opened = null;
    publish(header, projects, conversation);
    flush();
  }

  async function openSession(project: Project, id: string, replace = false) {
    const version = ++selectionVersion;
    try {
      const view = await visitSession(id, project);
      if (disposed || version !== selectionVersion || view.disposed) return;
      selectView(view);
      setPath(sessionPath(id), replace);
      writePreference('ash.last-session', JSON.stringify({ project: project.id, id }));
    } catch (error) {
      if (disposed || version !== selectionVersion) return;
      setPath(currentPath(), true);
      report(error);
    }
  }

  async function openProject(project: Project, replace = false) {
    const version = ++selectionVersion;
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
    const version = ++selectionVersion;
    try {
      const view = await (async () => {
        switch (target.kind) {
          case 'closed':
          case 'missing':
            return null;
          case 'project': {
            const project = projectRegistry.get(target.id);
            return project && !project.archived ? visitProject(project) : null;
          }
          case 'session': {
            const session = facts.sessions.get(target.id);
            const project = session && projectRegistry.get(session.project_id);
            return session && project
              ? visitSession(session.id, project)
              : (findSessionView(target.id) ?? null);
          }
        }
      })();
      if (disposed || version !== selectionVersion || view?.disposed) return null;
      const preview: BoardPreview =
        target.kind === 'session' && hydrated && !view ? { kind: 'missing', id: target.id } : target;
      const path = previewPath(preview);
      // Router replay of the same target must not undo an explicitly opened drawer.
      if (ui.surface.kind !== 'board' || previewPath(ui.surface.preview) !== path) closeDrawer(false);
      const selecting = view && !paneShows('preview', view);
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
      if (!disposed && version === selectionVersion) {
        setPath(currentPath(), true);
        report(error);
      }
      return null;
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

  async function resolveRoute(path: string, initial = false) {
    selectionVersion++;
    const route = parseRoute(path);
    switch (route.kind) {
      case 'home': {
        if (initial) {
          const saved = JSON.parse(readPreference('ash.last-session') || 'null');
          const session = saved?.id ? facts.sessions.get(saved.id) : undefined;
          const project = session ? projectRegistry.get(session.project_id) : undefined;
          if (session && project) {
            await openSession(project, session.id, true);
            return;
          }
          const lastProject = ui.projects.find((item) => item.id === readPreference('ash.last-project'));
          if (lastProject) {
            await openProject(lastProject, true);
            return;
          }
        }
        clearView();
        return;
      }
      case 'project': {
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
        const session = facts.sessions.get(route.sessionId);
        const project = session && projectRegistry.get(session.project_id);
        if (!session || !project) {
          setNotice('找不到该会话。');
          setPath('/', true);
          clearView();
          return;
        }
        if (openedSessionId() !== session.id || ui.opened?.projectId !== project.id)
          await openSession(project, session.id, true);
        else {
          ui.surface = { kind: 'session' };
          publish(header, projects);
          flush();
        }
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
        closeDrawer(false);
        resetNotice();
        publish(header, projects, conversation);
        closeContextMenu(false);
        flush();
        return;
      }
    }
  }

  async function navigate(project: Project, id: string) {
    if (ui.surface.kind === 'session' && ui.opened?.projectId === project.id && openedSessionId() === id) {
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
    const snapshot = projectSnapshot;
    setProjectOrderBusy(true);
    orderProjects(next);
    publish(projects);
    try {
      await rpc.call('project/reorder', { project_id: id, before_project_id: beforeProjectId });
    } catch (error) {
      if (!disposed && snapshot === projectSnapshot) {
        orderProjects(previous);
        publish(projects);
      }
      if (!disposed) report(error);
    } finally {
      setProjectOrderBusy(false);
    }
  }

  function beginNavigation(busy: NonNullable<typeof ui.busy>) {
    if (interactionLocked()) return false;
    ui.busy = busy;
    return true;
  }

  function endNavigation(ticket: object) {
    if (ui.busy?.ticket === ticket) ui.busy = null;
  }

  async function selectModel(model: string, origin: PaneOrigin) {
    const owner = origin.view;
    if (interactionLocked(owner) || owner.target().kind === 'creating') return;
    const session = owner.sessionId ? facts.sessions.get(owner.sessionId) : null;
    if (session?.active_message_id) return;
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
      if (owner.inflight.model !== ticket) return;
      if (sessionId) await loadModels();
    } catch (error) {
      if (owner.sessionId === null && owner.draftModel === model) owner.draftModel = previousDraftModel;
      if (owner.inflight.model === ticket && paneShows(origin.paneId, owner)) report(error);
    } finally {
      if (owner.inflight.model === ticket) owner.inflight.model = null;
      publish(header);
    }
  }

  async function submit(event: SubmitEvent, origin: PaneOrigin) {
    const owner = origin.view;
    event.preventDefault();
    const project = projectRegistry.get(owner.projectId);
    if (
      interactionLocked(owner) ||
      !viewReady(owner) ||
      !project ||
      (!owner.uncertain && !owner.composer.message.trim() && !owner.composer.attachments.length)
    )
      return;
    const text = owner.uncertain?.text ?? owner.composer.message;
    const input: Input =
      owner.uncertain?.input ?? messageInput(owner.composer.message, owner.composer.attachments);
    let sessionId = owner.sessionId;
    let messageId: string | null = null;
    const ticket = {};
    owner.inflight.send = ticket;
    const reading = paneShows(origin.paneId, owner) ? readingFor(origin.paneId, owner.key) : undefined;
    const wasFollowing = !!reading?.following;
    const scrollTop = reading?.scrollTop ?? 0;
    if (reading) reading.following = true;
    publish(header);
    try {
      await saveDraft(owner);
      if (owner.disposed) return;
      if (sessionId === null) {
        const target = owner.target();
        const model =
          target.kind === 'creating' ? target.request.model : (owner.draftModel ?? ui.models?.current);
        if (!model) throw new Error('模型尚未加载，请稍后重试。');
        const request = await saveOperation(
          owner,
          'create',
          target.kind === 'creating'
            ? target.request
            : {
                session_id: newId(),
                project_id: project.id,
                model,
              },
        );
        sessionId = request.session_id;
        owner.setTarget({ kind: 'creating', request });
        await rpc.call('session/create', request);
        if (disposed || findSessionView(sessionId) !== owner) return;
        const previewing = paneShows('preview', owner);
        await completeSession(owner, request.session_id);
        if (disposed || owner.disposed) return;
        if (previewing) ui.surface = { kind: 'board', preview: { kind: 'session', id: request.session_id } };
        if (previewing) {
          writePreference('ash.last-board', boardPath(sessionId));
        }
        publish(header);
        if (previewing) setPath(boardPath(sessionId), true);
        await waitForSession(sessionId);
        if (disposed || findSessionView(sessionId) !== owner) return;
        const showing = ui.surface.kind === 'board' ? paneShows('preview', owner) : ui.opened === owner;
        if (showing) {
          writePreference('ash.last-session', JSON.stringify({ project: project.id, id: sessionId }));
          if (ui.surface.kind !== 'board') setPath(sessionPath(sessionId), true);
        }
      }
      const uncertain = owner.uncertain;
      messageId = uncertain?.session === sessionId && uncertain.text === text ? uncertain.id : newId();
      const branch = uncertain?.branch ?? facts.sessions.get(sessionId)?.selected_branch_id;
      if (!branch) throw new Error('分支尚未就绪，请刷新后重试。');
      const mode = uncertain ? uncertain.mode : 'followup';
      owner.uncertain = await saveOperation(owner, 'uncertain', {
        id: messageId,
        session: sessionId,
        branch,
        text,
        input,
        mode,
      });
      await rpc.call('session/send', {
        branch_id: branch,
        message_id: messageId,
        input,
        mode,
      });
      await confirmSubmission(owner, messageId);
    } catch (error) {
      const rejected = error instanceof RpcError && error.kind !== 'OutcomeUnknown';
      if (rejected) {
        try {
          const target = owner.target();
          if (
            target.kind === 'creating' &&
            target.request.session_id === sessionId &&
            findSessionView(sessionId!) === owner
          ) {
            await clearOperation(owner, 'create', target.request);
            if (owner.target() === target) owner.setTarget({ kind: 'project' });
          }
          const pending = owner.uncertain;
          if (pending?.id === messageId) {
            await clearOperation(owner, 'uncertain', pending);
            if (owner.uncertain === pending) owner.uncertain = null;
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
    const ticket = {};
    if (!beginNavigation({ kind: 'copy', sourceId: source, ticket })) return;
    let sourceView: SessionView | undefined;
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
      sourceView.pendingCopy = request;
      await rpc.call('session/copy', request);
      await clearOperation(sourceView, 'copy', request);
      if (sourceView.pendingCopy === request) sourceView.pendingCopy = null;
      if (project && stillSelected()) {
        await waitForSession(request.session_id);
        if (stillSelected()) await navigate(project, request.session_id);
      }
    } catch (error) {
      if (error instanceof RpcError && error.kind !== 'OutcomeUnknown' && sourceView?.pendingCopy) {
        const pending = sourceView.pendingCopy;
        try {
          await clearOperation(sourceView, 'copy', pending);
          if (sourceView.pendingCopy === pending) sourceView.pendingCopy = null;
        } catch (storageError) {
          report(storageError);
        }
      }
      if (stillSelected()) report(error);
    } finally {
      endNavigation(ticket);
      publish(header);
    }
  }

  async function branch(action: BranchAction, target: string, origin: PaneOrigin) {
    const owner = origin.view;
    const session = owner.sessionId ? facts.sessions.get(owner.sessionId) : undefined;
    if (!session || interactionLocked(owner) || !viewReady(owner)) return;
    const revision = session.revision;
    const sessionId = session.id;
    const ticket = beginAction(owner, action);
    if (!ticket) return;
    publish(header);
    try {
      const saved = owner.pendingBranch;
      if (saved && (saved.action !== action || saved.target !== target))
        throw new Error('请先确认上次分支操作的结果。');
      const request = await saveOperation(
        owner,
        'branch',
        saved ?? {
          action,
          target,
          params: {
            session_id: sessionId,
            branch_id: action === 'select' ? target : newId(),
            expected_revision: revision,
            ...(action === 'fork'
              ? { after_message_id: target }
              : action === 'edit'
                ? { user_message_id: target }
                : action === 'regenerate'
                  ? { assistant_message_id: target, input_message_id: newId() }
                  : {}),
          },
        },
      );
      owner.pendingBranch = request;
      const result = await rpc.call<BranchChange>(
        action === 'select' ? 'branch/select' : `session/${action}`,
        request.params,
      );
      const current = facts.sessions.get(sessionId);
      if (disposed || findSessionView(sessionId) !== owner || !current) return;
      const returned = result.snapshot.sessions.find((session) => session.id === sessionId);
      // The observation may already have advanced beyond the command's snapshot.
      const observed =
        current.selected_branch_id === request.params.branch_id &&
        facts.branches.has(request.params.branch_id);
      if (!observed && returned && BigInt(returned.revision) >= BigInt(current.revision))
        install(result.snapshot);
      if (
        action !== 'edit' &&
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
          if (owner.pendingBranch === pending) owner.pendingBranch = null;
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
    const ticket = {};
    if (!view || !beginNavigation({ kind: 'archive', sessionId: id, ticket })) return;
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
      endNavigation(ticket);
      publish(header, projects);
    }
  }

  async function deleteSession(id: string) {
    const view = facts.sessions.get(id);
    if (!view) throw new Error('会话已删除。');
    const ticket = {};
    if (!beginNavigation({ kind: 'delete', sessionId: id, ticket }))
      throw new Error('正在执行其他操作，请稍后重试。');
    publish(header, projects);
    try {
      await rpc.call('session/delete', { session_id: id, expected_revision: view.revision });
    } finally {
      endNavigation(ticket);
      publish(header, projects);
    }
  }

  async function sessionAction(action: 'cancel' | 'compact', origin: PaneOrigin) {
    const owner = origin.view;
    const session = owner.sessionId ? facts.sessions.get(owner.sessionId) : undefined;
    if (!session) return;
    if (owner.inflight.action && (action !== 'cancel' || owner.inflight.action.kind === 'cancel')) return;
    const sessionId = session.id;
    const revision = session.revision;
    const active = session.active_message_id;
    const ticket = beginAction(owner, action, action === 'cancel');
    if (!ticket) return;
    publish(header);
    try {
      if (action === 'cancel') {
        if (active) await rpc.call('session/cancel', { session_id: sessionId, message_id: active });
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
  async function start() {
    if (disposed || starting) return;
    starting = true;
    subscriptions.reset();
    publish(header, conversation);
    try {
      const previousInstance = rpc.instanceId;
      await rpc.connect();
      if (previousInstance && previousInstance !== rpc.instanceId) facts.resetInstance();
      toolDetails.reset(previousInstance !== rpc.instanceId);
      if (disposed) return;
      if (!globalObservation) globalObservation = subscriptions.retain({ kind: 'projects' });
      await subscriptions.restore();
      await Promise.all([...projectRegistry.values()].map((project) => watchProject(project.id)));
      resetNotice();
      const initial = !hydrated;
      hydrated = true;
      await resolveRoute(navigation.path(), initial);
      void loadModels().catch(report);
      restoreTerminals();
      attempts = 0;
      publish(header, conversation);
    } catch (error) {
      report(error);
      recover();
    } finally {
      starting = false;
      document.querySelector('.app-shell')?.setAttribute('aria-busy', 'false');
    }
  }
  function recover() {
    publish(header, conversation);
    if (disposed || reconnect) return;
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
    subscriptions.reset();
    toolDetails.reset();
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
    const path = sessionPath(event.data.sessionId);
    setPath(path);
    if (hydrated) void resolveRoute(path).catch(report);
  };
  navigator.serviceWorker?.addEventListener('message', notificationClick);
  document.addEventListener('visibilitychange', visibility);
  window.addEventListener('pagehide', saveDraftsInBackground);
  bindActions({
    duplicateSession,
    branch,
    confirmBranch: async (origin) => {
      const pending = origin.view.pendingBranch;
      if (pending) await branch(pending.action, pending.target, origin);
    },
    confirmCopy: async (origin) => {
      const pending = origin.view.pendingCopy;
      if (pending) await duplicateSession(pending.source_session_id);
    },
    renameSession: async (id, title) => {
      const view = facts.sessions.get(id);
      if (!view) throw new Error('会话已删除。');
      await rpc.call('session/rename', { session_id: id, title, expected_revision: view.revision });
    },
    setSessionArchived,
    deleteSession,
    navigate,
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
    jumpToMessage: (id, origin) => {
      const reading = readingFor(origin.paneId, origin.view.key);
      stopFollowing(reading);
      reading.jumpTo = id;
      publish(conversation);
    },
    showBoard: () => {
      const saved = readPreference('ash.last-board');
      const route = saved ? parseRoute(saved) : null;
      setPath(saved && (route?.kind === 'board' || route?.kind === 'board-project') ? saved : boardPath());
    },
    showBots: () => setPath(botsPath()),
    showSessions: () => {
      const saved = JSON.parse(readPreference('ash.last-session') || 'null');
      const session = saved?.id
        ? facts.sessions.get(saved.id)
        : ui.opened && ui.opened.sessionId !== null
          ? facts.sessions.get(ui.opened.sessionId)
          : undefined;
      if (session) setPath(sessionPath(session.id));
      else if (ui.opened?.sessionId === null) setPath(projectPath(ui.opened.projectId));
      else setPath('/');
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
      selectionVersion++;
      if (recoveryEvents.onError === reportRecovery) recoveryEvents.onError = () => {};
      saveDraftsInBackground();
      void saveDraft(ui.opened).catch(report);
      if (reconnect) clearTimeout(reconnect);
      if (frame !== null) cancelAnimationFrame(frame);
      globalObservation?.release();
      for (const observation of projectSubscriptions.values()) observation.release();
      subscriptions.reset();
      rpc.disconnect();
      document.removeEventListener('visibilitychange', visibility);
      window.removeEventListener('pagehide', saveDraftsInBackground);
      navigator.serviceWorker?.removeEventListener('message', notificationClick);
    },
  };
}

/** Runs a session mutation for the pane that started it; stale failures stay quiet. */
export async function mutateSession(method: string, params: object, origin: PaneOrigin): Promise<boolean> {
  try {
    await rpc.call(method, params);
    return true;
  } catch (error) {
    if (paneShows(origin.paneId, origin.view))
      setNotice(error instanceof Error ? error.message : String(error));
    return false;
  }
}
