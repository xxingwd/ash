import { copyText } from './clipboard';
import { api, errorDetails } from './api';
import { createTranscript, applyBaseline, applySessionEvent, inputText } from './state';
import {
  ui,
  cachedViews,
  outboxes,
  disclosures,
  conversationNodes,
  revealEntry,
  projects,
  agents,
  messages,
  conversation,
  header,
  readPreference,
  writePreference,
  sessionsFor,
  workspaces,
  workspaceKey,
  saveWorkspace,
  setDisclosures,
  observeView,
  markRead,
  pauseTailFollow as holdTail,
  tailFollows,
  TAIL_HOLD_MS,
} from './store';
import { closeContextMenu, isMenuOpen } from './components/context-menu';
import { bindActions } from './actions';
import { drawer, closeDrawer, modalOpen, setNotice } from './overlays';
import { toast } from './components/feedback';
import { element as $ } from './dom';
import type { Baseline, SessionEvent, SessionView, SessionInput, Project, Pending, Models } from './types';

export function initialize() {
  const statusRequests = new Set<string>();
  const streams = new Map<string, EventSource>();
  const observedEntries = new Set<HTMLElement>();
  const transcriptResize = new ResizeObserver(() => {
    // Growth while following the tail sticks to the end. A disclosure hold opts
    // out, so expanding a tool grows downward instead of jumping the viewport.
    if (tailFollows() && ui.session) returnToBottom();
  });
  function requestId() {
    // getRandomValues works when this local service is opened over LAN HTTP, too.
    return Array.from(crypto.getRandomValues(new Uint8Array(16)), (value) =>
      value.toString(16).padStart(2, '0'),
    ).join('');
  }
  const notice = setNotice;
  function saveOpenProjects() {
    writePreference('ash.web-projects', JSON.stringify(ui.openProjects));
  }
  function setProjectCollapsed(directory: string, collapsed: boolean) {
    if (collapsed) {
      ui.collapsedProjects.add(directory);
      ui.sessionLimits.delete(directory);
    } else ui.collapsedProjects.delete(directory);
    writePreference('ash.web-collapsed-projects', JSON.stringify([...ui.collapsedProjects]));
    projects.publish();
  }
  async function loadProjects() {
    const version = ++ui.projectRequest;
    const projects = await Promise.all(
      ui.openProjects.map(async (entry) => {
        try {
          const [project] = await api<Project[]>(
            `/api/projects?directory=${encodeURIComponent(entry.directory)}`,
          );
          return project;
        } catch (cause) {
          const error = errorDetails(cause);
          return { ...entry, sessions: [], active_sessions: [], error: error.message };
        }
      }),
    );
    if (version !== ui.projectRequest) return;
    ui.projects = projects.filter((project): project is Project => !!project);
    for (const project of ui.projects)
      for (const view of project.active_sessions ?? [])
        observeView(view, view.id === ui.session && ui.ready && !document.hidden);
    if (ui.project)
      ui.project = ui.projects.find((project) => project.directory === ui.project!.directory) ?? null;
    renderProjects();
  }
  // The selected session streams over SSE. Poll other known active roots so their
  // sidebar status discovers external runs and settles after navigating away.
  const statusTimer = setInterval(() => {
    if (document.hidden) return;
    const ids = new Set(
      ui.projects.flatMap((project) => [
        ...project.sessions.map((session) => session.session_id),
        ...(project.active_sessions ?? []).map((view) => view.id),
      ]),
    );
    for (const id of ids) {
      const previous = cachedViews.get(id);
      if (id === ui.session || streams.has(id) || statusRequests.has(id) || !previous) continue;
      statusRequests.add(id);
      api<SessionView>(`/api/sessions/${encodeURIComponent(id!)}/view`)
        .then((view) => {
          if (id === ui.session || cachedViews.get(id) !== previous) return;
          observeView(view);
          renderProjects();
          if (view.phase !== previous?.phase && ['idle', 'closed'].includes(view.phase))
            loadProjects().catch(() => {});
        })
        .catch(() => {})
        .finally(() => statusRequests.delete(id));
    }
  }, 2000);
  function leaveStream() {
    ui.source = null;
    clearTimeout(ui.reconnectTimer ?? undefined);
    ui.reconnectTimer = null;
  }
  function disposeStream() {
    for (const source of streams.values()) source.close();
    streams.clear();
    for (const saved of workspaces.values()) saved.ready = false;
    ui.source = null;
    clearTimeout(ui.reconnectTimer ?? undefined);
    ui.reconnectTimer = null;
  }
  function resetConversation() {
    saveWorkspace();
    leaveStream();
    ui.version += 1;
    ui.session = null;
    ui.draft = false;
    ui.view = null;
    ui.ready = false;
    ui.selectedAgent = null;
    ui.transcript = createTranscript();
    ui.pending = [];
    ui.actionBusy = null;
    ui.scrollTop = 0;
    setDisclosures(new Map());
    ui.baselineLoaded = false;
    ui.following = true;
    ui.tailHoldUntil = 0;
    writePreference('ash.last-session', null);
    render();
    renderProjects();
  }
  function draftKey() {
    return ui.draft ? `ash.draft.project:${ui.project!.directory}` : `ash.draft.${ui.session}`;
  }
  function newDraft(project: Project) {
    if (ui.navigationBusy || project.error) return;
    closeContextMenu(false);
    setProjectCollapsed(project.directory, false);
    if (!ui.draft || ui.project?.directory !== project.directory) {
      resetConversation();
      ui.project = project;
      ui.draft = true;
      $<HTMLTextAreaElement>('#message-input').value = readPreference(draftKey()) || '';
    }
    writePreference('ash.last-session', JSON.stringify({ directory: project.directory, draft: true }));
    notice('');
    loadModels();
    render();
    renderProjects();
    resizeComposer();
    if (drawer() === 'projects') closeDrawer(false);
    $<HTMLTextAreaElement>('#message-input').focus({ preventScroll: true });
  }
  function activate(project: Project, view: SessionView) {
    saveWorkspace();
    const saved = workspaces.get(view.id);
    leaveStream();
    ui.version += 1;
    ui.project = project;
    ui.session = view.id;
    ui.draft = false;
    ui.view = view;
    ui.ready = !!saved?.ready && streams.has(view.id);
    ui.reconnectAttempts = 0;
    ui.selectedAgent = saved?.selectedAgent ?? view.id;
    ui.transcript = saved?.transcript ?? createTranscript();
    ui.scrollTop = saved?.scrollTop ?? 0;
    setDisclosures(saved?.disclosures ?? new Map());
    ui.baselineLoaded = saved?.baselineLoaded ?? false;
    ui.following = saved?.following ?? true;
    ui.tailHoldUntil = 0;
    ui.filter = saved?.filter ?? 'all';
    observeView(view, !!saved?.ready && !document.hidden);
    ui.pending = outboxes.get(view.id) ?? [];
    outboxes.set(view.id, ui.pending);
    ui.actionBusy = null;
    $<HTMLTextAreaElement>('#message-input').value = readPreference(`ash.draft.${view.id}`) || '';
    resizeComposer();
    writePreference('ash.last-session', JSON.stringify({ id: view.id, directory: project!.directory }));
    notice('');
    // Four retained pages leave room for ordinary API requests alongside SSE
    // under the browser's six-connection HTTP/1 limit. Include the active page.
    saveWorkspace();
    render();
    renderProjects();
    connectStream();
    loadModels();
    if (drawer() === 'projects') {
      closeDrawer(false);
      $('#conversation').focus({ preventScroll: true });
    }
  }
  function settlePending(pendings: Pending[], input: SessionInput, turnId: string) {
    const index = pendings.findIndex(
      (pending) =>
        !pending.existingTurns.has(turnId) && JSON.stringify(pending.input) === JSON.stringify(input),
    );
    if (index < 0) return false;
    pendings[index].observed = true;
    pendings.splice(index, 1);
    return true;
  }
  function reconcileInput(input: SessionInput, turnId: string, settled = false) {
    if (
      settlePending(ui.pending, input, turnId) &&
      !settled &&
      $<HTMLTextAreaElement>('#message-input').value === inputText(input)
    ) {
      $<HTMLTextAreaElement>('#message-input').value = '';
      writePreference(draftKey(), null);
      resizeComposer();
    }
  }
  function backgroundUpdate(id: string, kind: string, data: Baseline | SessionView | SessionEvent) {
    const saved = workspaces.get(id);
    if (!saved) return;
    if (kind === 'baseline') {
      const baseline = data as Baseline;
      applyBaseline(saved.transcript, baseline);
      saved.baselineLoaded = true;
      saved.ready = true;
      if (saved.transcript.active)
        settlePending(saved.pending, saved.transcript.active.input, saved.transcript.active.id);
      for (const turn of saved.transcript.turns) settlePending(saved.pending, turn.input, turn.id);
      observeView(baseline.view);
    } else if (kind === 'snapshot') observeView(data as SessionView);
    else if (kind === 'session') {
      const event = data as SessionEvent;
      if (event.kind === 'retrying') {
        const step = saved.transcript.active?.steps.length;
        saved.disclosures.delete(`thinking:${event.turn_id}:${step}`);
        saved.disclosures.delete(`thought:${event.turn_id}:${step}:0`);
      }
      applySessionEvent(saved.transcript, event);
      if (event.kind === 'started' || event.kind === 'finished') {
        const input = event.kind === 'started' ? event.input : event.turn.input;
        const turn = event.kind === 'started' ? event.turn_id : event.turn.id;
        settlePending(saved.pending, input, turn);
      }
      if (event.kind === 'finished') {
        const view = cachedViews.get(id);
        if (view) observeView({ ...view, last_turn: event.turn.id });
        loadProjects().catch(() => {});
      }
    }
    renderProjects();
  }
  function connectStream() {
    const id = ui.session!;
    const retained = streams.get(id);
    if (retained) {
      ui.source = retained;
      return;
    }
    const source = new EventSource(`/api/sessions/${encodeURIComponent(id)}/events`);
    streams.set(id, source);
    ui.source = source;
    const listen = <T>(kind: string, handle: (data: T) => void) =>
      source.addEventListener(kind, (event: MessageEvent) => {
        if (streams.get(id) !== source) return;
        try {
          const data = JSON.parse(event.data);
          if (ui.session === id && ui.source === source) handle(data);
          else backgroundUpdate(id, kind, data);
        } catch (cause) {
          const error = errorDetails(cause);
          notice(`读取会话更新失败：${error.message}`);
        }
      });
    listen<Baseline>('baseline', (baseline) => {
      const initial = !ui.baselineLoaded;
      ui.baselineLoaded = true;
      applyBaseline(ui.transcript, baseline);
      ui.view = baseline.view;
      observeView(baseline.view, !document.hidden);
      ui.ready = true;
      ui.reconnectAttempts = 0;
      if (ui.transcript.active) reconcileInput(ui.transcript.active.input, ui.transcript.active.id);
      for (const turn of ui.transcript.turns) reconcileInput(turn.input, turn.id, true);
      render();
      renderProjects();
      if (initial) returnToBottom();
    });
    listen<SessionView>('snapshot', (view) => {
      ui.view = view;
      observeView(view, view.id === ui.session && ui.ready && !document.hidden);
      renderHeader();
      renderAgents();
      renderProjects();
    });
    listen<SessionEvent>('session', (event) => {
      if (event.kind === 'retrying') {
        const step = ui.transcript.active?.steps.length;
        disclosures.delete(`thinking:${event.turn_id}:${step}`);
        disclosures.delete(`thought:${event.turn_id}:${step}:0`);
      }
      applySessionEvent(ui.transcript, event);
      if (event.kind === 'started') reconcileInput(event.input, event.turn_id);
      if (event.kind === 'discarded' && event.error) notice(event.error);
      if (event.kind === 'finished') {
        // Completion can precede its snapshot. Remember the finished turn even
        // when the browser is hidden, then let the snapshot settle activity.
        if (ui.view) observeView({ ...ui.view, last_turn: event.turn.id }, !document.hidden);
        loadProjects().catch(() => {});
        if (event.turn.result && typeof event.turn.result === 'object' && 'Failed' in event.turn.result)
          notice(event.turn.result.Failed);
      }
      scheduleRender();
    });
    const reconnect = () => {
      if (streams.get(id) !== source) return;
      source.close();
      streams.delete(id);
      const saved = workspaces.get(id);
      if (saved) saved.ready = false;
      if (ui.session === id && ui.source === source) {
        ui.source = null;
        ui.ready = false;
        renderHeader();
        recoverStream(ui.version);
      }
    };
    source.addEventListener('resync_required', reconnect);
    source.onerror = reconnect;
  }
  function recoverStream(version: number) {
    if (ui.reconnectTimer || version !== ui.version) return;
    const attempt = ui.reconnectAttempts++;
    if (attempt >= 3) {
      notice('无法重新连接。请检查服务，点击刷新状态重试。');
      return;
    }
    const project = ui.project,
      id = ui.session;
    ui.reconnectTimer = setTimeout(
      async () => {
        ui.reconnectTimer = null;
        try {
          await api<SessionView>(`/api/sessions/${encodeURIComponent(id!)}/resume`, {
            method: 'POST',
            body: { directory: project!.directory },
          });
          if (version === ui.version) {
            notice('');
            connectStream();
          }
        } catch (cause) {
          const error = errorDetails(cause);
          if (version !== ui.version) return;
          if (error.status && error.status < 500) {
            notice(error.message);
            return;
          }
          recoverStream(version);
        }
      },
      1000 * 2 ** attempt,
    );
  }

  async function navigate(project: Project, id: string) {
    if (ui.navigationBusy || (id && id === ui.session)) return;
    closeContextMenu(false);
    ui.navigationBusy = true;
    ui.openingSession = id;
    renderProjects();
    renderHeader();

    try {
      const cached = workspaces.has(id) ? cachedViews.get(id) : undefined;
      const view =
        cached && cached.phase !== 'closed'
          ? cached
          : await api<SessionView>(`/api/sessions/${encodeURIComponent(id!)}/resume`, {
              method: 'POST',
              body: { directory: project!.directory },
            });
      activate(project!, view);
    } catch (cause) {
      const error = errorDetails(cause);
      notice(error.message);
    } finally {
      ui.navigationBusy = false;
      ui.openingSession = null;
      renderProjects();
      renderHeader();
    }
  }
  function captureAnchor(container: HTMLElement) {
    const top = container.getBoundingClientRect().top;
    const node = [...container.querySelectorAll<HTMLElement>('[data-entry]')].find(
      (entry) => entry.getBoundingClientRect().bottom > top,
    );
    return node ? { node, offset: node.getBoundingClientRect().top - top } : null;
  }
  function returnToBottom() {
    ui.following = true;
    ui.tailHoldUntil = 0;
    const container = $('#conversation');
    container.scrollTop = container.scrollHeight;
    ui.scrollTop = container.scrollTop;
    updateScrollControl();
  }
  function updateScrollControl() {
    $('#scroll-bottom').classList.toggle('hidden', ui.following || !ui.session);
  }
  function renderProjects() {
    projects.publish();
  }
  function renderAgents() {
    agents.publish();
  }
  function renderMessages() {
    messages.publish();
  }
  function renderHeader() {
    ui.message = $<HTMLTextAreaElement>('#message-input').value;
    document.documentElement.classList.toggle('no-session', !ui.session);
    document.documentElement.classList.toggle('has-conversation', Boolean(ui.session || ui.draft));
    document.title = ui.session || ui.draft ? `${ui.view?.title || '新会话'} · Ash` : 'Ash · Agent workspace';
    header.publish();
  }
  let renderedWorkspace: string | null = null;
  function renderConversation() {
    const container = $('#conversation'),
      switching = renderedWorkspace !== workspaceKey(),
      following = tailFollows(),
      anchor = !switching && !following ? captureAnchor(container) : null;
    const top = switching ? ui.scrollTop : container.scrollTop;
    conversation.publish();
    for (const [id, source] of streams) {
      if (id !== ui.session && !workspaces.has(id)) {
        source.close();
        streams.delete(id);
      }
    }
    for (const node of observedEntries)
      if (!node.isConnected) {
        transcriptResize.unobserve(node);
        observedEntries.delete(node);
      }
    for (const node of container.querySelectorAll<HTMLElement>('.conversation-row'))
      if (!observedEntries.has(node)) {
        transcriptResize.observe(node);
        observedEntries.add(node);
      }
    if (following) container.scrollTop = container.scrollHeight;
    else {
      const node = anchor?.node;
      container.scrollTop = node
        ? container.scrollTop +
          node.getBoundingClientRect().top -
          container.getBoundingClientRect().top -
          anchor.offset
        : top;
    }
    ui.scrollTop = container.scrollTop;
    renderedWorkspace = workspaceKey();
    updateScrollControl();
  }

  function render() {
    renderHeader();
    renderConversation();
    renderAgents();
    renderMessages();
  }
  function scheduleRender() {
    if (ui.frame !== null) return;
    ui.frame = requestAnimationFrame(() => {
      ui.frame = null;
      render();
    });
  }

  async function submit(event: Event) {
    event.preventDefault();
    const text = $<HTMLTextAreaElement>('#message-input').value.trim();
    if (
      !text ||
      ui.sending ||
      ui.modelBusy ||
      ui.navigationBusy ||
      ui.actionBusy === 'cancel' ||
      (!ui.draft && (!ui.ready || !ui.session)) ||
      ['cancelling', 'closing', 'closed'].includes(ui.view?.phase ?? '')
    )
      return;
    let version = ui.version,
      id = ui.session,
      pending: Pending | undefined;
    const creating = ui.draft;
    const input: SessionInput = { source: 'user', input: { content: [{ Text: text }] } };
    ui.sending = true;
    ui.following = true;
    ui.tailHoldUntil = 0;
    notice('');
    try {
      if (ui.draft) {
        const project = ui.project!,
          key = draftKey();
        ui.navigationBusy = true;
        renderHeader();
        renderProjects();
        const view = await api<SessionView>('/api/sessions', {
          method: 'POST',
          body: { directory: project!.directory },
        });
        writePreference(`ash.draft.${view.id}`, text);
        writePreference(key, null);
        activate(project!, view);
        version = ui.version;
        id = view.id;
        ui.navigationBusy = false;
        loadProjects().catch(() => {});
      }
      pending = ui.pending.find(
        (entry) => entry.status === 'uncertain' && JSON.stringify(entry.input) === JSON.stringify(input),
      );
      if (!pending) {
        pending = {
          id: requestId(),
          input,
          status: 'sending',
          observed: false,
          existingTurns: new Set([...ui.transcript.turns.map((turn) => turn.id), ui.transcript.active?.id]),
        };
        ui.pending.push(pending);
      }
      pending.status = 'sending';
      render();
      await api(`/api/sessions/${encodeURIComponent(id!)}/messages`, {
        method: 'POST',
        body: { submission_id: pending.id, input: input.input },
      });
      pending.status = 'accepted';
      if (version === ui.version && $<HTMLTextAreaElement>('#message-input').value.trim() === text) {
        $<HTMLTextAreaElement>('#message-input').value = '';
        writePreference(`ash.draft.${id}`, null);
      }
    } catch (cause) {
      const error = errorDetails(cause);
      if (pending) {
        if (error.status) {
          const outbox = outboxes.get(id!) ?? [],
            index = outbox.indexOf(pending);
          if (index >= 0) outbox.splice(index, 1);
        } else pending.status = 'uncertain';
      }
      if (version === ui.version && !pending?.observed) {
        notice(pending && !error.status ? '发送结果尚未确认。重试同一条消息不会重复提交。' : error.message);
      }
    } finally {
      ui.sending = false;
      if (creating) ui.navigationBusy = false;
      if (version === ui.version) {
        render();
        renderProjects();
        if (ui.ready || ui.draft) $<HTMLTextAreaElement>('#message-input').focus({ preventScroll: true });
        resizeComposer();
      } else renderHeader();
    }
  }
  async function sessionAction(action: 'cancel' | 'compact') {
    if (!ui.session || !ui.view || ui.actionBusy) return;
    if (action === 'compact' && ui.view.phase !== 'idle') {
      toast('请等待当前任务结束后再压缩');
      return;
    }
    const version = ui.version,
      id = ui.session;
    ui.actionBusy = action;
    renderHeader();
    notice('');
    try {
      const result = await api<{ compacted: boolean }>(`/api/sessions/${encodeURIComponent(id!)}/${action}`, {
        method: 'POST',
      });
      if (action === 'compact' && result.compacted) {
        streams.get(id)?.close();
        streams.delete(id);
        const saved = workspaces.get(id);
        if (saved) saved.ready = false;
        if (version === ui.version) {
          leaveStream();
          ui.ready = false;
          connectStream();
        }
      }
      if (version === ui.version && action === 'compact')
        toast(result.compacted ? '历史已压缩' : '当前历史无需压缩');
    } catch (cause) {
      const error = errorDetails(cause);
      if (version === ui.version) notice(error.message);
    } finally {
      if (version === ui.version) {
        ui.actionBusy = null;
        renderHeader();
      }
    }
  }

  function highlightTurn(id: string) {
    const node = conversationNodes.get(id) ?? conversationNodes.get(`pending:${id}`);
    if (!node?.isConnected) return false;
    const container = $('#conversation');
    const delta = node.getBoundingClientRect().top - container.getBoundingClientRect().top - 16;
    if (Math.abs(delta) > 1) container.scrollTop += delta;
    for (const highlighted of container.querySelectorAll('.turn-highlight'))
      highlighted.classList.remove('turn-highlight');
    if (!window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      void node.offsetWidth;
      node.classList.add('turn-highlight');
    }
    if (drawer() === 'agents') closeDrawer(false);
    $('#conversation').focus({ preventScroll: true });
    updateScrollControl();
    return true;
  }
  function jumpToTurn(id: string) {
    ui.following = false;
    revealEntry(id);
    if (!highlightTurn(id)) requestAnimationFrame(() => highlightTurn(id));
  }
  function resizeComposer() {
    const input = $<HTMLTextAreaElement>('#message-input');
    input.style.height = 'auto';
    input.style.height = `${input.scrollHeight}px`;
  }
  let resizeFrame: number | null = null;
  const conversationResize = new ResizeObserver(() => {
    if (resizeFrame !== null) return;
    resizeFrame = requestAnimationFrame(() => {
      resizeFrame = null;
      if (ui.session || ui.draft) {
        resizeComposer();
        renderConversation();
      }
    });
  });
  conversationResize.observe($('#conversation'));
  function inputChanged() {
    if (ui.session || ui.draft)
      writePreference(draftKey(), $<HTMLTextAreaElement>('#message-input').value || null);
    resizeComposer();
    renderHeader();
  }
  let modelRequest = 0;
  async function loadModels() {
    const request = ++modelRequest,
      id = ui.session;
    ui.models = null;
    renderHeader();
    try {
      const models = await api<Models>(id ? `/api/sessions/${encodeURIComponent(id)}/model` : '/api/models');
      if (request === modelRequest && id === ui.session) {
        ui.models = models;
        renderHeader();
      }
    } catch (cause) {
      if (request === modelRequest) notice(`无法读取模型：${errorDetails(cause).message}`);
    }
  }
  async function selectModel(model: string) {
    if (
      ui.modelBusy ||
      ui.navigationBusy ||
      ui.sending ||
      (!ui.draft && (!ui.ready || ui.view?.phase !== 'idle'))
    )
      return;
    const version = ui.version,
      id = ui.session;
    ui.modelBusy = true;
    renderHeader();
    try {
      const models = await api<Models>(id ? `/api/sessions/${encodeURIComponent(id)}/model` : '/api/models', {
        method: 'POST',
        body: { model },
      });
      if (version === ui.version) {
        ui.models = models;
        if (models.warning) notice(models.warning);
      }
    } catch (cause) {
      if (version === ui.version) notice(`切换模型失败：${errorDetails(cause).message}`);
    } finally {
      ui.modelBusy = false;
      if (version !== ui.version) loadModels();
      renderHeader();
    }
  }
  async function refreshProjects() {
    try {
      await loadProjects();
    } catch (cause) {
      const error = errorDetails(cause);
      notice(error.message);
    }
  }
  async function refreshStatus() {
    const version = ui.version;
    if (!ui.session) return;
    if (!ui.ready) {
      ui.reconnectAttempts = 0;
      recoverStream(version);
      return;
    }
    try {
      const view = await api<SessionView>(`/api/sessions/${encodeURIComponent(ui.session!)}/view`);
      if (version === ui.version) {
        ui.view = view;
        render();
      }
    } catch (cause) {
      const error = errorDetails(cause);
      notice(error.message);
    }
  }
  $('#conversation').addEventListener(
    'wheel',
    (event) => {
      if (event.deltaY < 0) {
        ui.following = false;
        updateScrollControl();
      }
    },
    { passive: true },
  );
  $('#conversation').addEventListener(
    'scroll',
    () => {
      const container = $('#conversation');
      const atBottom = container.scrollHeight - container.clientHeight - container.scrollTop < 24;
      // Layout can dispatch scroll without moving scrollTop. Only upward movement
      // should turn off following; content growth is handled by the resize observer.
      // A disclosure hold must not be cleared by that same layout scroll.
      ui.following =
        performance.now() < ui.tailHoldUntil
          ? false
          : atBottom || (ui.following && container.scrollTop >= ui.scrollTop);
      ui.scrollTop = container.scrollTop;
      updateScrollControl();
    },
    { passive: true },
  );
  async function addProject(project: Project) {
    if (!ui.openProjects.some((entry) => entry.directory === project.directory))
      ui.openProjects.push(project);
    saveOpenProjects();
    await loadProjects();
    if (!ui.session) ui.project = ui.projects.find((entry) => entry.directory === project.directory) ?? null;
    render();
  }
  function removeProject(directory: string) {
    if (ui.navigationBusy) return;
    ui.openProjects = ui.openProjects.filter((entry) => entry.directory !== directory);
    ui.projects = ui.projects.filter((entry) => entry.directory !== directory);
    saveOpenProjects();
    setProjectCollapsed(directory, false);
    if (ui.project?.directory === directory) {
      ui.project = null;
      resetConversation();
    }
    renderProjects();
    renderHeader();
  }
  bindActions({
    newDraft,
    selectModel,
    navigate,
    sessionAction,
    setProjectCollapsed,
    copyText,
    removeProject,
    addProject,
    refreshProjects,
    refreshStatus,
    submit,
    inputChanged,
    jumpToTurn,
    returnToBottom,
    pauseTailFollow,
  });
  function pauseTailFollow() {
    holdTail();
    updateScrollControl();
    const session = ui.session;
    const until = ui.tailHoldUntil;
    window.setTimeout(() => {
      if (ui.session !== session || ui.tailHoldUntil !== until) return;
      const container = document.getElementById('conversation');
      if (!container) return;
      const atBottom = container.scrollHeight - container.clientHeight - container.scrollTop < 24;
      if (!atBottom) return;
      ui.tailHoldUntil = 0;
      ui.following = true;
      updateScrollControl();
    }, TAIL_HOLD_MS);
  }
  const shortcuts = (event: KeyboardEvent) => {
    if (event.defaultPrevented || event.isComposing || modalOpen() || isMenuOpen()) return;
    if (event.altKey && event.key.toLowerCase() === 'n' && ui.project) {
      event.preventDefault();
      newDraft(ui.project);
    }
  };
  window.addEventListener('keydown', shortcuts);
  window.addEventListener('pagehide', disposeStream);
  const restorePage = (event: PageTransitionEvent) => {
    if (event.persisted && ui.session) connectStream();
  };
  window.addEventListener('pageshow', restorePage);
  const readVisibleSession = () => {
    if (!document.hidden && ui.session && ui.ready) {
      markRead(ui.session);
      renderProjects();
    }
  };
  document.addEventListener('visibilitychange', readVisibleSession);

  async function start() {
    try {
      await loadProjects();
      let saved;
      try {
        saved = JSON.parse(readPreference('ash.last-session') ?? 'null');
      } catch {
        saved = null;
      }
      const project = ui.projects.find((project) => project.directory === saved?.directory);
      if (project && saved.draft) newDraft(project);
      else if (project && sessionsFor(project).some((session) => session.id === saved.id))
        await navigate(project, saved.id);
      else {
        ui.project = null;
        render();
      }
    } catch (cause) {
      const error = errorDetails(cause);
      notice(`加载项目失败：${error.message}。可在命令面板中刷新项目列表重试。`);
    } finally {
      $('.app-shell').setAttribute('aria-busy', 'false');
    }
  }
  render();
  start();
  return () => {
    disposeStream();
    clearInterval(statusTimer);
    transcriptResize.disconnect();
    conversationResize.disconnect();
    if (resizeFrame !== null) cancelAnimationFrame(resizeFrame);
    if (ui.frame !== null) cancelAnimationFrame(ui.frame);
    window.removeEventListener('keydown', shortcuts);
    window.removeEventListener('pagehide', disposeStream);
    window.removeEventListener('pageshow', restorePage);
    document.removeEventListener('visibilitychange', readVisibleSession);
  };
}
