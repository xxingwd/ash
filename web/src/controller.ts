import { v4 as newId } from 'uuid';
import { batch } from 'solid-js';
import {
  beginAction,
  composerFromInput,
  draftStorageKey,
  endAction,
  messageInput,
  sessionViews,
  visitSession,
} from './session-view';
import type { SessionView } from './session-view';
import { forgetReadings, readingFor, requestPaneFocus, boardFilters, saveBoardFilters } from './pane-state';
import { viewReady } from './pane-target';
import type { PaneOrigin } from './actions';
import { rpc, RpcError } from './rpc';
import { subscriptions } from './subscriptions';
import { bindActions } from './actions';
import {
  facts,
  ui,
  projectRegistry,
  projects,
  header,
  conversation,
  agents,
  messages,
  observeView,
  unread,
  readPreference,
  writePreference,
  openedSessionId,
  previewSessionId,
  sessionWatched,
  boardPreview,
  interactionLocked,
  paneShows,
  persistSubmission,
} from './store';
import { copyText } from './clipboard';
import { inputOf } from './state';
import { setNotice, closeDrawer } from './overlays';
import { closeContextMenu } from './components/context-menu';
import type { Project, Models, BranchChange, Input } from './protocol';
import type { Change, Snapshot } from './protocol';
import { parseRoute, projectPath, sessionPath, boardPath } from './navigation';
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
  const projectSubscriptions = new Map<string, ReturnType<typeof subscriptions.retain>>();
  const channels = [header, projects, conversation, agents, messages] as const;
  function publish(...selected: readonly { publish: () => void }[]) {
    batch(() => {
      for (const channel of selected.length ? selected : channels) channel.publish();
    });
  }
  const dirty = new Set<{ publish: () => void }>();
  function schedule(event: Change) {
    switch (event.kind) {
      case 'message_upsert':
        if (sessionWatched(event.message.session_id)) {
          dirty.add(conversation);
          dirty.add(header);
        }
        if (event.message.source) dirty.add(messages);
        dirty.add(agents);
        break;
      case 'branch':
        if (sessionWatched(event.branch.session_id)) {
          dirty.add(conversation);
          dirty.add(header);
        }
        break;
      case 'session_deleted':
        dirty.add(projects);
        if (event.session_id === openedSessionId() || event.session_id === previewSessionId()) {
          dirty.add(header);
          dirty.add(conversation);
        }
        dirty.add(agents);
        dirty.add(messages);
        break;
      case 'session':
        dirty.add(projects);
        dirty.add(agents);
        dirty.add(messages);
        if (sessionWatched(event.view.id)) {
          dirty.add(header);
          dirty.add(conversation);
        }
        break;
      case 'project':
        dirty.add(projects);
        dirty.add(header);
        break;
      case 'preferences':
        dirty.add(header);
        break;
    }
    schedulePublish();
  }
  function schedulePublish(...selected: { publish: () => void }[]) {
    for (const channel of selected) dirty.add(channel);
    if (frame !== null || !dirty.size) return;
    frame = requestAnimationFrame(() => {
      frame = null;
      batch(() => {
        for (const channel of dirty) channel.publish();
      });
      dirty.clear();
    });
  }
  function install(snapshot: Snapshot) {
    if (snapshot.scope.kind === 'projects') {
      projectRegistry.clear();
      for (const project of snapshot.projects) projectRegistry.set(project.id, project);
    }
    const known = new Set(facts.sessions.keys());
    for (const session of snapshot.sessions) void notifyCompletion(facts.sessions.get(session.id), session);
    facts.install(snapshot);
    if (snapshot.scope.kind === 'session') {
      const view = sessionViews.get(snapshot.scope.session_id);
      if (view) view.loaded = true;
    }
    for (const id of known) if (!facts.sessions.has(id)) forgetSession(id);
    confirmInput();
    publish();
  }
  function forgetSession(id: string) {
    subscriptions.forgetSession(id);
    unread.delete(id);
    sessionViews.delete(id);
    forgetReadings(id);
    for (const key of ['draft', 'uncertain', 'copy', 'branch']) writePreference(`ash.${key}.${id}`, null);
    if (openedSessionId() === id) {
      ui.opened = null;
      if (ui.surface.kind !== 'board') setPath('/', true);
      writePreference('ash.last-session', null);
    }
    const preview = boardPreview();
    if (preview.kind !== 'closed' && preview.id === id) {
      ui.surface = { kind: 'board', preview: { kind: 'missing', id } };
      publish(header, conversation);
    }
  }
  function change(event: Change) {
    if (event.kind === 'project') {
      projectRegistry.set(event.project.id, event.project);
      if (!projectSubscriptions.has(event.project.id)) void watchProject(event.project.id).catch(report);
    }
    if (event.kind === 'preferences') void loadModels().catch(report);
    if (event.kind === 'session') {
      observeView(event.view);
      void notifyCompletion(facts.sessions.get(event.view.id), event.view);
    }
    facts.apply(event);
    if (event.kind === 'session_deleted') forgetSession(event.session_id);
    confirmInput();
    schedule(event);
  }
  const report = (error: unknown) => setNotice(error instanceof Error ? error.message : String(error));
  function confirmInput() {
    for (const view of sessionViews.values()) {
      const pending = view.uncertain;
      if (!pending || pending.session !== view.id) continue;
      const message = facts.messages.get(pending.id);
      if (
        !message ||
        message.session_id !== pending.session ||
        message.role !== 'user' ||
        message.source ||
        JSON.stringify(inputOf(message)) !== JSON.stringify(pending.input)
      )
        continue;
      writePreference(`ash.uncertain.${pending.session}`, null);
      view.uncertain = null;
      if (view.message === pending.text) {
        view.message = '';
        view.attachments = [];
        saveDraft(view);
      }
    }
  }
  subscriptions.install = install;
  subscriptions.change = change;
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
  function restoreDraft(view: SessionView) {
    const saved = readPreference(draftStorageKey(view)) || '';
    try {
      const draft = JSON.parse(saved);
      view.message = draft.text || '';
      view.attachments = draft.attachments || [];
    } catch {
      view.message = '';
      view.attachments = [];
    }
    const sessionId = view.draft ? '' : view.id;
    try {
      view.uncertain = JSON.parse(readPreference(`ash.uncertain.${sessionId}`) || 'null');
      view.pendingCopy = JSON.parse(readPreference(`ash.copy.${sessionId}`) || 'null');
      view.pendingBranch = JSON.parse(readPreference(`ash.branch.${sessionId}`) || 'null');
      if (view.uncertain && !view.message && !view.attachments.length) {
        const restored = composerFromInput(view.uncertain.input);
        view.message = restored.message;
        view.attachments = restored.attachments;
      }
    } catch {
      view.uncertain = null;
      view.pendingCopy = null;
      view.pendingBranch = null;
    }
  }
  function saveDraft(view: SessionView | null) {
    if (!view) return;
    writePreference(
      draftStorageKey(view),
      view.message || view.attachments.length
        ? JSON.stringify({ text: view.message, attachments: view.attachments })
        : null,
    );
  }
  function selectView(project: Project, id: string, draft = false) {
    saveDraft(ui.opened);
    ui.surface = { kind: 'session' };
    const cached = sessionViews.has(id);
    ui.opened = visitSession(id, project, draft);
    if (!cached) restoreDraft(ui.opened);
    unread.delete(id);
    setNotice('');
    publish(header, projects, conversation);
    closeContextMenu(false);
    closeDrawer(false);
  }

  function setPath(path: string, replace = false) {
    if (navigation.path() !== path) navigation.navigate(path, replace);
  }

  function clearView() {
    if (!ui.opened && ui.surface.kind === 'session') return;
    saveDraft(ui.opened);
    ui.surface = { kind: 'session' };
    ui.opened = null;
    publish(header, projects, conversation);
  }

  function openSession(project: Project, id: string, replace = false) {
    selectView(project, id);
    setPath(sessionPath(id), replace);
    writePreference('ash.last-session', JSON.stringify({ project: project.id, id }));
  }

  function openDraft(project: Project, replace = false) {
    const id = readPreference(`ash.draft-id.${project.id}`) || newId();
    writePreference(`ash.draft-id.${project.id}`, id);
    selectView(project, id, true);
    setPath(projectPath(project.id), replace);
    writePreference('ash.last-project', project.id);
    writePreference('ash.last-session', null);
    requestPaneFocus('primary', id);
    header.publish();
  }

  function resolveRoute(path: string, initial = false) {
    const route = parseRoute(path);
    switch (route.kind) {
      case 'home': {
        if (initial) {
          const saved = JSON.parse(readPreference('ash.last-session') || 'null');
          const session = saved?.id ? facts.sessions.get(saved.id) : undefined;
          const project = session ? projectRegistry.get(session.project_id) : undefined;
          if (session && project) {
            openSession(project, session.id, true);
            return;
          }
          const draftProject = ui.projects.find((item) => item.id === readPreference('ash.last-project'));
          if (draftProject) {
            openDraft(draftProject, true);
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
        ui.surface = { kind: 'session' };
        if (!ui.opened?.draft || ui.opened.projectId !== project.id) openDraft(project, true);
        else publish(header);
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
        ui.surface = { kind: 'session' };
        if (openedSessionId() !== session.id || ui.opened?.projectId !== project.id)
          selectView(project, session.id);
        else publish(header, projects);
        return;
      }
      case 'unknown':
        setNotice('页面地址无效。');
        setPath('/', true);
        clearView();
        return;
      case 'board': {
        const previewId = route.previewId;
        ui.surface = {
          kind: 'board',
          preview: !previewId
            ? { kind: 'closed' }
            : hydrated && !facts.sessions.has(previewId)
              ? { kind: 'missing', id: previewId }
              : { kind: 'session', id: previewId },
        };
        writePreference('ash.last-board', boardPath(previewId));
        publish(header, projects, conversation);
        closeContextMenu(false);
        closeDrawer(false);
        return;
      }
    }
  }

  function navigate(project: Project, id: string) {
    if (ui.surface.kind === 'session' && ui.opened?.projectId === project.id && openedSessionId() === id) {
      closeDrawer(false);
      return;
    }
    openSession(project, id);
  }
  let modelRequest = 0;
  async function loadModels() {
    const request = ++modelRequest;
    const models = await rpc.call<Models>('model/list', { current: null });
    if (disposed || request !== modelRequest) return;
    ui.models = models;
    header.publish();
  }
  function beginNavigation(busy: NonNullable<typeof ui.busy>) {
    if (interactionLocked()) return false;
    ui.busy = busy;
    return true;
  }

  function endNavigation(ticket: object) {
    if (ui.busy?.ticket === ticket) ui.busy = null;
  }

  function restoreComposer(view: SessionView, input: Input, paneId: string) {
    const restored = composerFromInput(input);
    view.message = view.message.trim()
      ? restored.message
        ? `${restored.message}\n\n${view.message}`
        : view.message
      : restored.message;
    view.attachments = [...restored.attachments, ...view.attachments];
    saveDraft(view);
    if (!paneShows(paneId, view.id)) return;
    requestPaneFocus(paneId, view.id, true);
    header.publish();
  }

  async function selectModel(model: string, origin: PaneOrigin) {
    const owner = origin.view;
    if (owner.inflight.model) return;
    const session = owner.draft ? null : facts.sessions.get(owner.id);
    if (session?.active_message_id) return;
    const ticket = {};
    const sessionId = session?.id;
    const revision = session?.revision;
    owner.inflight.model = ticket;
    header.publish();
    try {
      if (sessionId && revision)
        await rpc.call('session/setModel', {
          session_id: sessionId,
          model,
          expected_revision: revision,
        });
      else if (owner.draft) await rpc.call('model/setDefault', { model });
      if (owner.inflight.model !== ticket) return;
      await loadModels();
    } catch (error) {
      if (owner.inflight.model === ticket && paneShows(origin.paneId, origin.view.id)) report(error);
    } finally {
      if (owner.inflight.model === ticket) owner.inflight.model = null;
      header.publish();
    }
  }

  async function submit(event: SubmitEvent, origin: PaneOrigin) {
    const owner = origin.view;
    event.preventDefault();
    const project = projectRegistry.get(owner.projectId);
    if (
      owner.inflight.send ||
      !viewReady(owner) ||
      !project ||
      (!owner.uncertain && !owner.message.trim() && !owner.attachments.length)
    )
      return;
    const text = owner.uncertain?.text ?? owner.message;
    const input: Input = owner.uncertain?.input ?? messageInput(owner.message, owner.attachments);
    const sourceDraftKey = draftStorageKey(owner);
    const savedDraft = readPreference(sourceDraftKey);
    let sessionId = owner.draft ? null : owner.id;
    let messageId: string | null = null;
    const ticket = {};
    owner.inflight.send = ticket;
    header.publish();
    try {
      if (!sessionId) {
        sessionId = owner.id;
        writePreference(`ash.draft-id.${project.id}`, sessionId);
        await rpc.call('session/create', {
          session_id: sessionId,
          project_id: project.id,
          model: ui.models?.current ?? null,
        });
        owner.draft = false;
        writePreference(`ash.draft.${sessionId}`, JSON.stringify({ text, attachments: owner.attachments }));
        if (!paneShows(origin.paneId, origin.view.id)) return;
        header.publish();
        await waitForSession(sessionId);
        if (!paneShows(origin.paneId, origin.view.id)) return;
        writePreference('ash.last-session', JSON.stringify({ project: project.id, id: sessionId }));
        if (ui.surface.kind !== 'board') setPath(sessionPath(sessionId), true);
      }
      const uncertain = owner.uncertain;
      messageId = uncertain?.session === sessionId && uncertain.text === text ? uncertain.id : newId();
      const branch = uncertain?.branch ?? facts.sessions.get(sessionId)?.selected_branch_id;
      if (!branch) throw new Error('分支尚未就绪，请刷新后重试。');
      const submission = { id: messageId, session: sessionId, branch, text, input };
      persistSubmission(`ash.uncertain.${sessionId}`, submission);
      owner.uncertain = submission;
      await rpc.call('session/send', {
        branch_id: branch,
        message_id: messageId,
        input,
      });
      writePreference(`ash.uncertain.${sessionId}`, null);
      if (readPreference(sourceDraftKey) === savedDraft) writePreference(sourceDraftKey, null);
      writePreference(`ash.draft-id.${project.id}`, null);
      owner.uncertain = null;
      if (owner.message === text) {
        owner.message = '';
        owner.attachments = [];
        saveDraft(owner);
      }
    } catch (error) {
      if (messageId && sessionId && error instanceof RpcError && error.kind !== 'OutcomeUnknown') {
        writePreference(`ash.uncertain.${sessionId}`, null);
        owner.uncertain = null;
      }
      if (paneShows(origin.paneId, origin.view.id)) report(error);
    } finally {
      if (owner.inflight.send === ticket) owner.inflight.send = null;
      publish(header);
    }
  }

  async function duplicateSession(source: string) {
    const opened = ui.opened;
    const ticket = {};
    if (!beginNavigation({ kind: 'copy', sourceId: source, ticket })) return;
    const key = `ash.copy.${source}`;
    header.publish();
    try {
      const request = JSON.parse(readPreference(key) || 'null') ?? {
        source_session_id: source,
        session_id: newId(),
      };
      persistSubmission(key, request);
      const sourceView = opened && !opened.draft && opened.id === source ? opened : null;
      if (sourceView) sourceView.pendingCopy = request;
      await rpc.call('session/copy', request);
      writePreference(key, null);
      if (sourceView?.pendingCopy?.source_session_id === source) sourceView.pendingCopy = null;
      const project = ui.projects.find((item) => item.id === facts.sessions.get(source)?.project_id);
      if (project && ui.opened === opened) {
        await waitForSession(request.session_id);
        if (ui.opened === opened) navigate(project, request.session_id);
      }
    } catch (error) {
      if (ui.opened === opened) report(error);
    } finally {
      endNavigation(ticket);
      publish(header, conversation);
    }
  }

  async function branch(
    action: 'fork' | 'edit' | 'regenerate' | 'select',
    target: string,
    origin: PaneOrigin,
  ) {
    const owner = origin.view;
    const session = owner.draft ? undefined : facts.sessions.get(owner.id);
    if (!session || owner.inflight.action) return;
    const key = `ash.branch.${session.id}`;
    const revision = session.revision;
    const sessionId = session.id;
    const ticket = beginAction(owner, action);
    if (!ticket) return;
    header.publish();
    try {
      const saved = JSON.parse(readPreference(key) || 'null');
      if (saved && (saved.action !== action || saved.target !== target))
        throw new Error('请先确认上次分支操作的结果。');
      const request = saved ?? {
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
      };
      persistSubmission(key, request);
      owner.pendingBranch = request;
      const result = await rpc.call<BranchChange>(
        action === 'select' ? 'branch/select' : `session/${action}`,
        request.params,
      );
      install(result.snapshot);
      if (paneShows(origin.paneId, origin.view.id)) readingFor(origin.paneId, sessionId).following = true;
      if (result.draft) restoreComposer(owner, result.draft, origin.paneId);
      writePreference(key, null);
      owner.pendingBranch = null;
    } catch (error) {
      if (error instanceof RpcError && error.kind !== 'OutcomeUnknown') {
        writePreference(key, null);
        owner.pendingBranch = null;
      }
      if (paneShows(origin.paneId, origin.view.id)) report(error);
    } finally {
      endAction(owner, ticket);
      publish(header, conversation);
    }
  }

  async function setSessionMark(id: string, mark: 'archived', value: boolean) {
    const opened = ui.opened;
    const view = facts.sessions.get(id);
    const ticket = {};
    if (!view || !beginNavigation({ kind: 'archive', sessionId: id, ticket })) return;
    schedulePublish(header, projects);
    try {
      await rpc.call('session/setMark', { session_id: id, mark, value, expected_revision: view.revision });
      const project = projectRegistry.get(view.project_id);
      if (!value && project?.archived)
        await rpc.call('project/create', { directory: project.directory, name: project.name });
    } catch (error) {
      if (ui.opened === opened) report(error);
    } finally {
      endNavigation(ticket);
      schedulePublish(header, projects);
    }
  }

  async function deleteSession(id: string) {
    const opened = ui.opened;
    const view = facts.sessions.get(id);
    if (
      !view ||
      interactionLocked() ||
      !window.confirm(`永久删除“${view.title || '新会话'}”？会话及其子 Agent 的记录将被删除，无法恢复。`)
    )
      return;
    const ticket = {};
    if (!beginNavigation({ kind: 'delete', sessionId: id, ticket })) return;
    schedulePublish(header, projects);
    try {
      await rpc.call('session/delete', { session_id: id, expected_revision: view.revision });
    } catch (error) {
      if (ui.opened === opened) report(error);
    } finally {
      endNavigation(ticket);
      schedulePublish(header, projects);
    }
  }

  async function sessionAction(action: 'cancel' | 'compact', origin: PaneOrigin) {
    const owner = origin.view;
    const session = owner.draft ? undefined : facts.sessions.get(owner.id);
    if (!session) return;
    if (owner.inflight.action && (action !== 'cancel' || owner.inflight.action.kind === 'cancel')) return;
    const sessionId = session.id;
    const revision = session.revision;
    const active = session.active_message_id;
    const ticket = beginAction(owner, action, action === 'cancel');
    if (!ticket) return;
    header.publish();
    try {
      if (action === 'cancel') {
        if (active) await rpc.call('session/cancel', { session_id: sessionId, message_id: active });
      } else {
        await rpc.call('session/compact', { session_id: sessionId, expected_revision: revision });
      }
    } catch (error) {
      if (paneShows(origin.paneId, origin.view.id)) report(error);
    } finally {
      endAction(owner, ticket);
      schedulePublish(header);
    }
  }

  async function rootAction(action: 'stop' | 'resume', origin: PaneOrigin) {
    const owner = origin.view;
    const session = owner.draft ? undefined : facts.sessions.get(owner.id);
    if (!session) return;
    const rootId = session.root_id;
    const ticket = beginAction(owner, action);
    if (!ticket) return;
    header.publish();
    try {
      await rpc.call(action === 'stop' ? 'session/stop' : 'session/resume', { root_id: rootId });
    } catch (error) {
      if (owner.inflight.action?.ticket === ticket && paneShows(origin.paneId, origin.view.id)) report(error);
    } finally {
      endAction(owner, ticket);
      schedulePublish(header);
    }
  }
  let globalObservation: ReturnType<typeof subscriptions.retain> | null = null;
  async function start() {
    if (disposed || starting) return;
    starting = true;
    subscriptions.reset();
    publish(header, conversation);
    try {
      await rpc.connect();
      if (disposed) return;
      if (!globalObservation) globalObservation = subscriptions.retain({ kind: 'projects' });
      await subscriptions.restore();
      await Promise.all([...projectRegistry.values()].map((project) => watchProject(project.id)));
      setNotice('');
      const initial = !hydrated;
      hydrated = true;
      resolveRoute(navigation.path(), initial);
      void loadModels().catch(report);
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
    recover();
  };
  const visibility = () => {
    if (document.hidden) saveDraft(ui.opened);
    else if (!rpc.connected) {
      attempts = 0;
      void start();
    }
  };
  const notificationClick = (event: MessageEvent) => {
    if (event.data?.type !== 'ash:open-session' || typeof event.data.sessionId !== 'string') return;
    const path = sessionPath(event.data.sessionId);
    setPath(path);
    if (hydrated) resolveRoute(path);
  };
  navigator.serviceWorker?.addEventListener('message', notificationClick);
  document.addEventListener('visibilitychange', visibility);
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
    setSessionMark,
    deleteSession,
    navigate,
    newDraft: openDraft,
    selectModel,
    submit,
    sessionAction,
    copyText,
    setProjectCollapsed: (directory, value) => {
      if (value) ui.collapsedProjects.add(directory);
      else ui.collapsedProjects.delete(directory);
      projects.publish();
    },
    addProject: async (project) => {
      projectRegistry.set(project.id, project);
      await watchProject(project.id);
      openDraft(project);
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
    inputChanged: (view) => {
      saveDraft(view);
      header.publish();
    },
    jumpToMessage: (id, origin) => {
      const reading = readingFor(origin.paneId, origin.view.id);
      reading.following = false;
      reading.jumpTo = id;
      conversation.publish();
    },
    showBoard: () => {
      const saved = readPreference('ash.last-board');
      setPath(saved && parseRoute(saved).kind === 'board' ? saved : boardPath());
    },
    showSessions: () => {
      const saved = JSON.parse(readPreference('ash.last-session') || 'null');
      const session = saved?.id
        ? facts.sessions.get(saved.id)
        : ui.opened && !ui.opened.draft
          ? facts.sessions.get(ui.opened.id)
          : undefined;
      if (session) setPath(sessionPath(session.id));
      else if (ui.opened?.draft) setPath(projectPath(ui.opened.projectId));
      else setPath('/');
    },
    previewSession: (id) => {
      ui.surface = { kind: 'board', preview: { kind: 'session', id } };
      setPath(boardPath(id));
      writePreference('ash.last-board', boardPath(id));
    },
    openPreviewed: () => {
      const preview = boardPreview();
      if (preview.kind !== 'session') return;
      const session = facts.sessions.get(preview.id);
      const project = session && projectRegistry.get(session.project_id);
      if (!session || !project) return;
      openSession(project, session.id);
    },
    closePreview: () => {
      ui.surface = { kind: 'board', preview: { kind: 'closed' } };
      setPath(boardPath());
      writePreference('ash.last-board', boardPath());
      publish(header, conversation);
    },
    filterBoard: (patch) => {
      const next = { ...boardFilters(), ...patch };
      saveBoardFilters(next);
      publish(header, projects);
    },
    rootAction,
  });
  void start();
  return {
    routeChanged: (path: string) => {
      if (hydrated) resolveRoute(path);
    },
    dispose: () => {
      disposed = true;
      saveDraft(ui.opened);
      if (reconnect) clearTimeout(reconnect);
      if (frame !== null) cancelAnimationFrame(frame);
      globalObservation?.release();
      for (const observation of projectSubscriptions.values()) observation.release();
      subscriptions.reset();
      rpc.disconnect();
      document.removeEventListener('visibilitychange', visibility);
      navigator.serviceWorker?.removeEventListener('message', notificationClick);
    },
  };
}

export async function mutateSession(
  method: string,
  sessionId: string,
  params: object = {},
): Promise<boolean> {
  try {
    await rpc.call(method, { session_id: sessionId, ...params });
    return true;
  } catch (error) {
    setNotice(error instanceof Error ? error.message : String(error));
    return false;
  }
}
