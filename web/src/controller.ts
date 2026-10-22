import { v4 as newId } from 'uuid';
import { batch, createMemo, createEffect, onCleanup } from 'solid-js';
import { composerFromInput, messageInput, sessionViews, visitSession } from './session-view';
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
  persistSubmission,
} from './store';
import { copyText } from './clipboard';
import { inputOf } from './state';
import { setNotice, closeDrawer } from './overlays';
import { closeContextMenu } from './components/context-menu';
import type { Project, Models } from './protocol';
import type { Change, Snapshot, BranchChange, Input } from './protocol';
import { parseRoute, projectPath, sessionPath } from './navigation';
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
  function schedule(event: Change, currentSession: string | null) {
    switch (event.kind) {
      case 'message_upsert':
        if (event.message.session_id === ui.session) {
          dirty.add(conversation);
          dirty.add(header);
        }
        if (event.message.source) dirty.add(messages);
        dirty.add(agents);
        break;
      case 'branch':
        if (event.branch.session_id === ui.session) {
          dirty.add(conversation);
          dirty.add(header);
        }
        break;
      case 'session_deleted':
        dirty.add(projects);
        if (event.session_id === currentSession) {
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
        if (event.view.id === ui.session) {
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
  function schedulePublish(...channels: { publish: () => void }[]) {
    for (const channel of channels) dirty.add(channel);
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
    for (const key of ['draft', 'uncertain', 'copy', 'branch']) writePreference(`ash.${key}.${id}`, null);
    if (ui.session === id) {
      ui.current = null;
      setPath('/', true);
      writePreference('ash.last-session', null);
    }
  }
  function change(event: Change) {
    const currentSession = ui.session;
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
    schedule(event, currentSession);
  }
  const report = (error: unknown) => setNotice(error instanceof Error ? error.message : String(error));
  function confirmInput() {
    const pending = ui.local.uncertain;
    if (!pending || pending.session !== ui.session) return;
    const message = facts.messages.get(pending.id);
    if (
      !message ||
      message.session_id !== pending.session ||
      message.role !== 'user' ||
      message.source ||
      JSON.stringify(inputOf(message)) !== JSON.stringify(pending.input)
    )
      return;
    writePreference(`ash.uncertain.${pending.session}`, null);
    ui.local.uncertain = null;
    if (ui.local.message === pending.text) {
      ui.local.message = '';
      ui.local.attachments = [];
      saveDraft();
      resizeComposer();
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
  const selectedSession = createMemo(() => {
    header.version();
    return ui.session;
  });
  createEffect(() => {
    const id = selectedSession();
    if (!id) return;
    const observation = subscriptions.retain({ kind: 'session', session_id: id });
    let disposed = false;
    void observation.ready.catch((error) => {
      if (!disposed) report(error);
    });
    onCleanup(() => {
      disposed = true;
      observation.release();
    });
  });
  async function waitForSession(id: string) {
    const observation = subscriptions.retain({ kind: 'session', session_id: id });
    try {
      await observation.ready;
    } finally {
      observation.release();
    }
  }
  const draftKey = (view = ui.current) => `ash.draft.${view ? (view.draft ? view.projectId : view.id) : ''}`;
  function restoreDraft() {
    const saved = readPreference(draftKey()) || '';
    try {
      const draft = JSON.parse(saved);
      ui.local.message = draft.text || '';
      ui.local.attachments = draft.attachments || [];
    } catch {
      ui.local.message = '';
      ui.local.attachments = [];
    }
    try {
      ui.local.uncertain = JSON.parse(readPreference(`ash.uncertain.${ui.session ?? ''}`) || 'null');
      ui.local.pendingCopy = JSON.parse(readPreference(`ash.copy.${ui.session ?? ''}`) || 'null');
      ui.local.pendingBranch = JSON.parse(readPreference(`ash.branch.${ui.session ?? ''}`) || 'null');
      if (ui.local.uncertain && !ui.local.message && !ui.local.attachments.length) {
        const restored = composerFromInput(ui.local.uncertain.input);
        ui.local.message = restored.message;
        ui.local.attachments = restored.attachments;
      }
    } catch {
      ui.local.uncertain = null;
      ui.local.pendingCopy = null;
      ui.local.pendingBranch = null;
    }
    resizeComposer();
  }
  function saveDraft(view = ui.current) {
    if (!view) return;
    writePreference(
      draftKey(view),
      view.message || view.attachments.length
        ? JSON.stringify({ text: view.message, attachments: view.attachments })
        : null,
    );
  }
  function selectView(project: Project, id: string, draft = false) {
    saveDraft();
    const cached = sessionViews.has(id);
    ui.current = visitSession(id, project, draft);
    if (!cached) restoreDraft();
    else resizeComposer();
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
    if (!ui.current) return;
    saveDraft();
    ui.current = null;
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
    document.getElementById('message-input')?.focus();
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
          const draftProject = ui.projects.find((p) => p.id === readPreference('ash.last-project'));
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
        if (!ui.draft || ui.project?.id !== project.id) openDraft(project, true);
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
        if (ui.session !== session.id || ui.project?.id !== project.id) selectView(project, session.id);
        return;
      }
      case 'unknown':
        setNotice('页面地址无效。');
        setPath('/', true);
        clearView();
    }
  }

  function navigate(project: Project, id: string) {
    if (ui.project?.id === project.id && ui.session === id) {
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
  async function selectModel(model: string) {
    const owner = ui.current;
    const local = ui.local;
    if (local.modelBusy || ui.view?.active_message_id) return;
    local.modelBusy = true;
    header.publish();
    try {
      if (ui.view)
        await rpc.call('session/setModel', {
          session_id: ui.view.id,
          model,
          expected_revision: ui.view.revision,
        });
      else await rpc.call('model/setDefault', { model });
      await loadModels();
    } catch (error) {
      if (ui.current === owner) report(error);
    } finally {
      local.modelBusy = false;
      header.publish();
    }
  }
  async function submit(event: SubmitEvent) {
    const owner = ui.current;
    const local = ui.local;
    event.preventDefault();
    if (
      local.sending ||
      !ui.ready ||
      !ui.project ||
      (!local.uncertain && !local.message.trim() && !local.attachments.length)
    )
      return;
    const text = local.uncertain?.text ?? local.message,
      input: Input = local.uncertain?.input ?? messageInput(local.message, local.attachments),
      sourceDraftKey = draftKey(),
      savedDraft = readPreference(sourceDraftKey),
      project = ui.project;
    let sessionId = ui.session,
      messageId: string | null = null;
    local.sending = true;
    header.publish();
    try {
      if (!sessionId) {
        sessionId = ui.current!.id;
        writePreference(`ash.draft-id.${project.id}`, sessionId);
        await rpc.call('session/create', {
          session_id: sessionId,
          project_id: project.id,
          model: ui.models?.current ?? null,
        });
        owner!.draft = false;
        writePreference(`ash.draft.${sessionId}`, JSON.stringify({ text, attachments: local.attachments }));
        if (ui.current !== owner) return;
        header.publish();
        await waitForSession(sessionId);
        if (ui.current !== owner) return;
        writePreference('ash.last-session', JSON.stringify({ project: project.id, id: sessionId }));
        setPath(sessionPath(sessionId), true);
      }
      const uncertain = local.uncertain;
      messageId = uncertain?.session === sessionId && uncertain.text === text ? uncertain.id : newId();
      const branch = uncertain?.branch ?? facts.sessions.get(sessionId)?.selected_branch_id;
      if (!branch) throw new Error('分支尚未就绪，请刷新后重试。');
      const submission = { id: messageId, session: sessionId, branch, text, input };
      persistSubmission(`ash.uncertain.${sessionId}`, submission);
      local.uncertain = submission;
      await rpc.call('session/send', {
        branch_id: branch,
        message_id: messageId,
        input,
      });
      writePreference(`ash.uncertain.${sessionId}`, null);
      if (readPreference(sourceDraftKey) === savedDraft) writePreference(sourceDraftKey, null);
      writePreference(`ash.draft-id.${project.id}`, null);
      local.uncertain = null;
      if (local.message === text) {
        local.message = '';
        local.attachments = [];
        saveDraft(owner);
        if (ui.current === owner) resizeComposer();
      }
    } catch (error) {
      if (messageId && sessionId && error instanceof RpcError && error.kind !== 'OutcomeUnknown') {
        writePreference(`ash.uncertain.${sessionId}`, null);
        local.uncertain = null;
      }
      if (ui.current === owner) report(error);
    } finally {
      local.sending = false;
      publish(header);
    }
  }
  async function duplicateSession(source: string) {
    const owner = ui.current;
    const local = ui.local;
    if (local.actionBusy) return;
    const key = `ash.copy.${source}`;
    local.actionBusy = 'copy';
    header.publish();
    try {
      const request = JSON.parse(readPreference(key) || 'null') ?? {
        source_session_id: source,
        session_id: newId(),
      };
      persistSubmission(key, request);
      if (ui.session === source) local.pendingCopy = request;
      await rpc.call('session/copy', request);
      writePreference(key, null);
      if (local.pendingCopy?.source_session_id === source) local.pendingCopy = null;
      const project = ui.projects.find((p) => p.id === facts.sessions.get(source)?.project_id);
      if (project && ui.current === owner) {
        await waitForSession(request.session_id);
        if (ui.current === owner) navigate(project, request.session_id);
      }
    } catch (error) {
      if (ui.current === owner) report(error);
    } finally {
      local.actionBusy = null;
      publish(header, conversation);
    }
  }
  function restoreInput(input: Input, view = ui.current) {
    if (!view) return;
    const restored = composerFromInput(input);
    view.message = view.message.trim()
      ? restored.message
        ? `${restored.message}\n\n${view.message}`
        : view.message
      : restored.message;
    view.attachments = [...restored.attachments, ...view.attachments];
    saveDraft(view);
    if (ui.current !== view) return;
    resizeComposer();
    header.publish();
    requestAnimationFrame(() => {
      const field = document.querySelector<HTMLTextAreaElement>('#message-input');
      field?.focus();
      field?.setSelectionRange(field.value.length, field.value.length);
    });
  }
  async function branch(action: 'fork' | 'edit' | 'regenerate' | 'select', target: string) {
    const owner = ui.current;
    const local = ui.local;
    const session = ui.view;
    if (!session || local.actionBusy) return;
    const key = `ash.branch.${session.id}`;
    local.actionBusy = action;
    header.publish();
    try {
      const saved = JSON.parse(readPreference(key) || 'null');
      if (saved && (saved.action !== action || saved.target !== target))
        throw new Error('请先确认上次分支操作的结果。');
      const request = saved ?? {
        action,
        target,
        params: {
          session_id: session.id,
          branch_id: action === 'select' ? target : newId(),
          expected_revision: session.revision,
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
      local.pendingBranch = request;
      const result = await rpc.call<BranchChange>(
        action === 'select' ? 'branch/select' : `session/${action}`,
        request.params,
      );
      if (ui.session === session.id) {
        // The subscription may already have delivered a newer update for this branch.
        if (ui.view?.selected_branch_id !== request.params.branch_id) install(result.snapshot);
        local.following = true;
      }
      if (result.draft) restoreInput(result.draft, owner);
      writePreference(key, null);
      local.pendingBranch = null;
    } catch (error) {
      if (error instanceof RpcError && error.kind !== 'OutcomeUnknown') {
        writePreference(key, null);
        local.pendingBranch = null;
      }
      if (ui.current === owner) report(error);
    } finally {
      local.actionBusy = null;
      publish(header, conversation);
    }
  }
  async function setSessionMark(id: string, mark: 'archived', value: boolean) {
    const owner = ui.current;
    const local = ui.local;
    const view = facts.sessions.get(id);
    if (!view || local.actionBusy) return;
    local.actionBusy = `archive:${id}`;
    schedulePublish(header, projects);
    try {
      await rpc.call('session/setMark', { session_id: id, mark, value, expected_revision: view.revision });
      const project = projectRegistry.get(view.project_id);
      if (!value && project?.archived)
        await rpc.call('project/create', { directory: project.directory, name: project.name });
    } catch (error) {
      if (ui.current === owner) report(error);
    } finally {
      local.actionBusy = null;
      schedulePublish(header, projects);
    }
  }
  async function deleteSession(id: string) {
    const owner = ui.current;
    const local = ui.local;
    const view = facts.sessions.get(id);
    if (
      !view ||
      local.actionBusy ||
      !window.confirm(`永久删除“${view.title || '新会话'}”？会话及其子 Agent 的记录将被删除，无法恢复。`)
    )
      return;
    local.actionBusy = `delete:${id}`;
    schedulePublish(header, projects);
    try {
      await rpc.call('session/delete', { session_id: id, expected_revision: view.revision });
    } catch (error) {
      if (ui.current === owner) report(error);
    } finally {
      local.actionBusy = null;
      schedulePublish(header, projects);
    }
  }
  async function sessionAction(action: 'cancel' | 'compact') {
    const owner = ui.current;
    const local = ui.local;
    const session = ui.view;
    if (!session || (local.actionBusy && (action !== 'cancel' || local.actionBusy === 'cancel'))) return;
    local.actionBusy = action;
    header.publish();
    try {
      if (action === 'cancel') {
        const active = session.active_message_id;
        if (active) {
          await rpc.call('session/cancel', { session_id: session.id, message_id: active });
        }
      } else {
        await rpc.call('session/compact', { session_id: session.id, expected_revision: session.revision });
      }
    } catch (error) {
      if (ui.current === owner) report(error);
    } finally {
      if (local.actionBusy === action) local.actionBusy = null;
      schedulePublish(header);
    }
  }
  function resizeComposer() {
    requestAnimationFrame(() => {
      const input = document.querySelector<HTMLTextAreaElement>('#message-input');
      if (input) {
        input.style.height = 'auto';
        input.style.height = `${input.scrollHeight}px`;
      }
    });
  }
  function returnToBottom() {
    ui.local.following = true;
    const container = document.getElementById('conversation');
    if (container) container.scrollTop = container.scrollHeight;
    document.getElementById('scroll-bottom')?.classList.add('hidden');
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
    if (document.hidden) saveDraft();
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
    confirmBranch: async () => {
      const pending = ui.local.pendingBranch;
      if (pending) await branch(pending.action, pending.target);
    },
    confirmCopy: async () => {
      const pending = ui.local.pendingCopy;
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
      const project = ui.projects.find((p) => p.directory === directory);
      if (!project) return;
      void rpc.call('project/remove', { project_id: project.id }).catch(report);
      if (ui.project?.id === project.id) {
        clearView();
        setPath('/', true);
      }
    },
    refresh: async () => {
      attempts = 0;
      await start();
    },
    inputChanged: () => {
      saveDraft();
      resizeComposer();
      header.publish();
    },
    jumpToMessage: (id) => {
      ui.local.following = false;
      if (ui.session && !document.getElementById(`message-${id}`)) {
        ui.local.historyStart = id;
        conversation.publish();
      }
      document
        .getElementById(`message-${id}`)
        ?.querySelector('.conversation-step')
        ?.scrollIntoView({ block: 'center' });
    },
    returnToBottom,
    pauseTailFollow: () => {
      ui.local.following = false;
      ui.local.tailHoldUntil = performance.now() + 1000;
    },
  });
  void start();
  return {
    routeChanged: (path: string) => {
      if (hydrated) resolveRoute(path);
    },
    dispose: () => {
      disposed = true;
      saveDraft();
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
export async function mutateSession(method: string, params: object = {}): Promise<boolean> {
  const view = ui.view;
  if (!view) return false;
  try {
    await rpc.call(method, { session_id: view.id, ...params });
    return true;
  } catch (error) {
    setNotice(error instanceof Error ? error.message : String(error));
    return false;
  }
}
