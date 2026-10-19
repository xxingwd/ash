import { v4 as newId } from 'uuid';
import { batch } from 'solid-js';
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
import { setNotice, closeDrawer } from './overlays';
import { closeContextMenu } from './components/context-menu';
import type { Project, Models } from './types';
import type { Change, Snapshot, ForkPoint } from './protocol';

export function initialize() {
  let starting = false;
  let disposed = false,
    frame: number | null = null,
    reconnect: ReturnType<typeof setTimeout> | null = null,
    attempts = 0;
  const projectSubscriptions = new Map<string, ReturnType<typeof subscriptions.retain>>();
  let detail: ReturnType<typeof subscriptions.retain> | null = null,
    navigation = 0;
  function publish() {
    batch(() => {
      header.publish();
      projects.publish();
      conversation.publish();
      agents.publish();
      messages.publish();
    });
  }
  const dirty = new Set<{ publish: () => void }>();
  function schedule(event: Change, currentSession: string | null) {
    switch (event.kind) {
      case 'preview':
        if (event.preview.session_id === ui.session) dirty.add(conversation);
        break;
      case 'entry':
        if (event.entry.session_id === ui.session) {
          dirty.add(conversation);
          dirty.add(header);
        }
        if (event.entry.body.kind === 'input' && event.entry.body.source.kind === 'agent')
          dirty.add(messages);
        break;
      case 'turn':
        if (event.turn.session_id === ui.session) dirty.add(conversation);
        dirty.add(agents);
        dirty.add(messages);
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
    facts.install(snapshot);
    for (const id of known) if (!facts.sessions.has(id)) forgetSession(id);
    confirmInput();
    publish();
  }
  function forgetSession(id: string) {
    subscriptions.forgetSession(id);
    unread.delete(id);
    ui.historyStarts.delete(id);
    for (const key of ['draft', 'uncertain', 'copy']) writePreference(`ash.${key}.${id}`, null);
    if (ui.session === id) {
      navigation++;
      void clearDetails();
      ui.session = null;
      ui.draft = false;
      ui.message = '';
      ui.uncertain = null;
      ui.pendingCopy = null;
      ui.version++;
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
    if (event.kind === 'session') observeView(event.view);
    facts.apply(event);
    if (event.kind === 'session_deleted') forgetSession(event.session_id);
    confirmInput();
    schedule(event, currentSession);
  }
  const report = (error: unknown) => setNotice(error instanceof Error ? error.message : String(error));
  function confirmInput() {
    const pending = ui.uncertain;
    if (!pending || pending.session !== ui.session) return;
    const entry = facts.entries.get(pending.id);
    if (
      !entry ||
      entry.session_id !== pending.session ||
      entry.body.kind !== 'input' ||
      entry.body.source.kind !== 'user'
    )
      return;
    const content = entry.body.input.content;
    if (content.length !== 1 || content[0].kind !== 'text' || content[0].text !== pending.text) return;
    writePreference(`ash.uncertain.${pending.session}`, null);
    ui.uncertain = null;
    if (ui.message === pending.text) {
      ui.message = '';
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
  async function clearDetails() {
    detail?.release();
    detail = null;
  }
  async function watchDetail(id: string, version = navigation) {
    await clearDetails();
    const observation = subscriptions.retain({ kind: 'session', session_id: id });
    detail = observation;
    await observation.ready;
    if (version !== navigation || ui.session !== id) {
      observation.release();
      return;
    }
    ui.ready = true;
    publish();
  }
  const draftKey = () => `ash.draft.${ui.session ?? ui.project?.id ?? ''}`;
  function restoreDraft() {
    ui.message = readPreference(draftKey()) || '';
    try {
      ui.uncertain = JSON.parse(readPreference(`ash.uncertain.${ui.session ?? ''}`) || 'null');
      ui.pendingCopy = JSON.parse(readPreference(`ash.copy.${ui.session ?? ''}`) || 'null');
      if (ui.uncertain && !ui.message) ui.message = ui.uncertain.text;
    } catch {
      ui.uncertain = null;
      ui.pendingCopy = null;
    }
    resizeComposer();
  }
  function saveDraft() {
    writePreference(draftKey(), ui.message || null);
  }
  async function navigate(project: Project, id: string) {
    if (ui.project?.id === project.id && ui.session === id && detail) {
      closeDrawer(false);
      return;
    }
    if (ui.navigationBusy) return;
    const version = ++navigation;
    unread.delete(id);
    saveDraft();
    ui.navigationBusy = true;
    ui.openingSession = id;
    ui.ready = false;
    publish();
    try {
      await watchProject(project.id);
      await clearDetails();
      if (version !== navigation) return;
      ui.project = project;
      ui.session = id;
      ui.draft = false;
      ui.following = true;
      ui.version++;
      restoreDraft();
      await watchDetail(id, version);
      if (version !== navigation) return;
      writePreference('ash.last-session', JSON.stringify({ project: project.id, id }));
      await loadModels();
      closeDrawer(false);
    } catch (error) {
      report(error);
    } finally {
      ui.navigationBusy = false;
      ui.openingSession = null;
      publish();
    }
  }
  let draftId: string | null = null;
  function newDraft(project: Project) {
    saveDraft();
    navigation++;
    void clearDetails().catch(report);
    ui.project = project;
    ui.session = null;
    ui.draft = true;
    ui.ready = rpc.connected;
    ui.version++;
    ui.uncertain = null;
    draftId = readPreference(`ash.draft-id.${project.id}`) || newId();
    writePreference(`ash.draft-id.${project.id}`, draftId);
    restoreDraft();
    writePreference('ash.last-project', project.id);
    writePreference('ash.last-session', null);
    publish();
    void loadModels().catch(report);
    closeContextMenu(false);
    closeDrawer(false);
    document.getElementById('message-input')?.focus();
  }
  async function loadModels() {
    ui.models = await rpc.call<Models>('model/list', { current: ui.view?.model ?? null });
    header.publish();
  }
  async function selectModel(model: string) {
    if (ui.modelBusy || ui.view?.active_turn) return;
    ui.modelBusy = true;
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
      report(error);
    } finally {
      ui.modelBusy = false;
      header.publish();
    }
  }
  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (ui.sending || !ui.ready || !ui.project || (!ui.uncertain && !ui.message.trim())) return;
    const text = ui.uncertain?.text ?? ui.message,
      sourceDraftKey = draftKey(),
      project = ui.project,
      version = navigation;
    let sessionId = ui.session,
      entryId: string | null = null;
    ui.sending = true;
    header.publish();
    try {
      if (!sessionId) {
        sessionId = draftId ?? newId();
        draftId = sessionId;
        writePreference(`ash.draft-id.${project.id}`, sessionId);
        await rpc.call('session/create', {
          session_id: sessionId,
          project_id: project.id,
          model: ui.models?.current ?? null,
        });
        if (version !== navigation) return;
        ui.session = sessionId;
        ui.draft = false;
        writePreference(`ash.draft.${sessionId}`, text);
        writePreference('ash.last-session', JSON.stringify({ project: project.id, id: sessionId }));
        await watchDetail(sessionId, version);
        if (version !== navigation) return;
      }
      const uncertain = ui.uncertain;
      entryId = uncertain?.session === sessionId && uncertain.text === text ? uncertain.id : newId();
      const submission = { id: entryId, session: sessionId, text };
      persistSubmission(`ash.uncertain.${sessionId}`, submission);
      if (version === navigation) ui.uncertain = submission;
      await rpc.call('session/send', {
        session_id: sessionId,
        entry_id: entryId,
        input: { content: [{ kind: 'text', text }] },
      });
      writePreference(`ash.uncertain.${sessionId}`, null);
      if (readPreference(sourceDraftKey) === text) writePreference(sourceDraftKey, null);
      writePreference(`ash.draft-id.${project.id}`, null);
      if (version === navigation) {
        draftId = null;
        ui.uncertain = null;
        if (ui.message === text) {
          ui.message = '';
          saveDraft();
          resizeComposer();
        }
      }
    } catch (error) {
      if (entryId && sessionId && error instanceof RpcError && error.kind !== 'OutcomeUnknown') {
        writePreference(`ash.uncertain.${sessionId}`, null);
        if (version === navigation) ui.uncertain = null;
      }
      report(error);
    } finally {
      ui.sending = false;
      publish();
    }
  }
  async function duplicateSession(source: string, point?: ForkPoint, draft?: string) {
    if (ui.actionBusy) return;
    const key = `ash.copy.${source}`;
    ui.actionBusy = 'copy';
    header.publish();
    try {
      const saved = JSON.parse(readPreference(key) || 'null') as typeof ui.pendingCopy;
      if (saved && JSON.stringify(saved.point) !== JSON.stringify(point))
        throw new Error('请先确认上次复制或分支操作的结果。');
      const request = saved ?? {
        source_session_id: source,
        session_id: newId(),
        ...(point ? { point } : {}),
        ...(draft !== undefined ? { draft } : {}),
      };
      persistSubmission(key, request);
      if (ui.session === source) ui.pendingCopy = request;
      await rpc.call(point ? 'session/fork' : 'session/copy', {
        source_session_id: request.source_session_id,
        session_id: request.session_id,
        ...(request.point ? { point: request.point } : {}),
      });
      if (request.draft !== undefined) {
        localStorage.setItem(`ash.draft.${request.session_id}`, request.draft);
      }
      writePreference(key, null);
      if (ui.session === source) ui.pendingCopy = null;
      const project = ui.projects.find((p) => p.id === facts.sessions.get(source)?.project_id);
      if (project) await navigate(project, request.session_id);
    } catch (error) {
      if (error instanceof RpcError && error.kind !== 'OutcomeUnknown') {
        writePreference(key, null);
        if (ui.session === source) ui.pendingCopy = null;
      }
      report(error);
    } finally {
      ui.actionBusy = null;
      publish();
    }
  }
  async function setSessionMark(id: string, mark: 'archived', value: boolean) {
    const view = facts.sessions.get(id);
    if (!view || ui.actionBusy) return;
    ui.actionBusy = `archive:${id}`;
    schedulePublish(header, projects);
    try {
      await rpc.call('session/setMark', { session_id: id, mark, value, expected_revision: view.revision });
      const project = projectRegistry.get(view.project_id);
      if (!value && project?.archived)
        await rpc.call('project/create', { directory: project.directory, name: project.name });
    } catch (error) {
      report(error);
    } finally {
      ui.actionBusy = null;
      schedulePublish(header, projects);
    }
  }
  async function deleteSession(id: string) {
    const view = facts.sessions.get(id);
    if (
      !view ||
      ui.actionBusy ||
      !window.confirm(`永久删除“${view.title || '新会话'}”？会话及其子 Agent 的记录将被删除，无法恢复。`)
    )
      return;
    ui.actionBusy = `delete:${id}`;
    schedulePublish(header, projects);
    try {
      await rpc.call('session/delete', { session_id: id, expected_revision: view.revision });
    } catch (error) {
      report(error);
    } finally {
      ui.actionBusy = null;
      schedulePublish(header, projects);
    }
  }
  async function sessionAction(action: 'cancel' | 'compact') {
    const session = ui.view;
    if (!session || (ui.actionBusy && (action !== 'cancel' || ui.actionBusy === 'cancel'))) return;
    ui.actionBusy = action;
    header.publish();
    try {
      if (action === 'cancel') {
        const active = session.active_turn;
        if (active) {
          await rpc.call('session/cancel', { session_id: session.id, turn_id: active.id });
        }
      } else {
        await rpc.call('session/compact', { session_id: session.id, expected_revision: session.revision });
      }
    } catch (error) {
      report(error);
    } finally {
      if (ui.actionBusy === action) ui.actionBusy = null;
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
    ui.following = true;
    const container = document.getElementById('conversation');
    if (container) container.scrollTop = container.scrollHeight;
    document.getElementById('scroll-bottom')?.classList.add('hidden');
  }
  let globalObservation: ReturnType<typeof subscriptions.retain> | null = null;
  async function start() {
    if (disposed || document.hidden || starting) return;
    starting = true;
    ui.ready = false;
    subscriptions.reset();
    publish();
    try {
      await rpc.connect();
      if (disposed) return;
      if (!globalObservation) globalObservation = subscriptions.retain({ kind: 'projects' });
      await globalObservation.ready;
      await subscriptions.restore();
      for (const project of projectRegistry.values()) await watchProject(project.id);
      if ((ui.session && ui.project) || ui.draft) ui.ready = true;
      else {
        const saved = JSON.parse(readPreference('ash.last-session') || 'null');
        const project = ui.projects.find((p) => p.id === saved?.project);
        if (project && saved?.id && facts.sessions.has(saved.id)) await navigate(project, saved.id);
        else {
          const draftProject = ui.projects.find((p) => p.id === readPreference('ash.last-project'));
          if (draftProject) newDraft(draftProject);
          else if (ui.draft) ui.ready = true;
        }
      }
      await loadModels();
      attempts = 0;
      setNotice('');
      publish();
    } catch (error) {
      report(error);
      recover();
    } finally {
      starting = false;
      document.querySelector('.app-shell')?.setAttribute('aria-busy', 'false');
    }
  }
  function recover() {
    ui.ready = false;
    publish();
    if (disposed || document.hidden || reconnect) return;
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
    if (document.hidden) {
      saveDraft();
      subscriptions.reset();
      rpc.disconnect();
      if (reconnect) clearTimeout(reconnect);
      reconnect = null;
      ui.ready = false;
      publish();
    } else {
      attempts = 0;
      void start();
    }
  };
  document.addEventListener('visibilitychange', visibility);
  bindActions({
    duplicateSession,
    confirmCopy: async () => {
      const pending = ui.pendingCopy;
      if (pending) await duplicateSession(pending.source_session_id, pending.point, pending.draft);
    },
    renameSession: async (id, title) => {
      const view = facts.sessions.get(id);
      if (!view) throw new Error('会话已删除。');
      await rpc.call('session/rename', { session_id: id, title, expected_revision: view.revision });
    },
    setSessionMark,
    deleteSession,
    navigate,
    newDraft,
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
      newDraft(project);
    },
    removeProject: (directory) => {
      const project = ui.projects.find((p) => p.directory === directory);
      if (!project) return;
      void rpc.call('project/remove', { project_id: project.id }).catch(report);
      if (ui.project?.id === project.id) {
        void clearDetails();
        ui.project = null;
        ui.session = null;
        ui.draft = false;
        publish();
      }
    },
    refreshProjects: async () => {
      attempts = 0;
      await start();
    },
    refreshStatus: async () => {
      attempts = 0;
      await start();
    },
    inputChanged: () => {
      saveDraft();
      resizeComposer();
      header.publish();
    },
    jumpToTurn: (id) => {
      ui.following = false;
      if (ui.session && !document.getElementById(`entry-${id}`)) {
        ui.historyStarts.set(ui.session, id);
        conversation.publish();
      }
      document
        .getElementById(`entry-${id}`)
        ?.querySelector('.conversation-step')
        ?.scrollIntoView({ block: 'center' });
    },
    returnToBottom,
    pauseTailFollow: () => {
      ui.following = false;
      ui.tailHoldUntil = performance.now() + 1000;
    },
  });
  void start();
  return () => {
    disposed = true;
    saveDraft();
    if (reconnect) clearTimeout(reconnect);
    if (frame !== null) cancelAnimationFrame(frame);
    detail?.release();
    globalObservation?.release();
    for (const observation of projectSubscriptions.values()) observation.release();
    subscriptions.reset();
    rpc.disconnect();
    document.removeEventListener('visibilitychange', visibility);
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
