import { preserveListMoves } from '../list-moves';
import { ScrollArea } from './scroll-area';
import { Collapsible } from '@kobalte/core/collapsible';
import { Drawer } from './drawer';
import { RowMenu, closeContextMenu } from './context-menu';
import {
  closeDrawer,
  openProjectDialog,
  openSettings,
  openCommandPalette,
  setArchiveBatchTarget,
} from '../overlays';
import { Button } from '@kobalte/core/button';
import { Link } from '@kobalte/core/link';
import { actions } from '../actions';
import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import {
  DragDropProvider,
  DragOverlay,
  createDraggable,
  createDroppable,
  useDragDropContext,
} from '@thisbeyond/solid-dnd';
import {
  facts,
  header,
  isRunning,
  openedSession,
  openedSessionId,
  phaseLabel,
  projectName,
  projectRegistry,
  projectOrderBusy,
  projects,
  sessionChildren,
  sessionsFor,
  ui,
  unread,
  recentSessions,
  visibleSessionIds,
  previewSessionId,
} from '../store';
import { sessionOrder } from '../session-order';
import { subscriptions } from '../subscriptions';
import type { Project } from '../protocol';
import { SessionGroup } from './session-group';
import { Icon, Spinner } from './icon';
import { IconButton } from './icon-button';
import { Tooltip, TooltipTrigger } from './tooltip';
import { FileIcon } from './file-icon';
import { Brand } from './brand';
import styles from './sidebar.module.css';
import { toggleSide } from '../layout';
import {
  agentExpanded,
  projectCollapsed,
  createSessionLimit,
  setAgentExpanded,
  setProjectCollapsed,
} from '../sidebar-state';
import { shortcutLabel } from '../shortcuts';
import { PanelLeftClose } from 'lucide-solid';
import { botEnabled, botName } from '../bots-api';
import { useBots } from './bots';

function SessionStatus(props: { view: Parameters<typeof phaseLabel>[0]; unread: boolean }) {
  const busy = () => isRunning(props.view ?? undefined);
  return (
    <>
      <Show when={props.unread}>
        <span
          class="session-state unread"
          role="img"
          aria-label="执行结束，有未读消息"
          title="执行结束，有未读消息"
        >
          <span class="unread-dot" />
        </span>
      </Show>
      <Show when={busy()}>
        <span
          class="session-state loading"
          role="img"
          aria-label={phaseLabel(props.view)}
          title={phaseLabel(props.view)}
        >
          <Spinner />
        </span>
      </Show>
    </>
  );
}

export function Sidebar() {
  const botMode = createMemo(() => {
    header.version();
    return ui.surface.kind === 'bots';
  });
  const [rangeVersion, setRangeVersion] = createSignal(0);
  let viewport!: HTMLDivElement;
  return (
    <Drawer name="projects" class={`left-rail ${styles.root}`} label="项目与会话导航">
      <header class="sidebar-header">
        <Brand />
        <div class="sidebar-actions">
          <IconButton
            class="icon-button desktop-left-toggle"
            aria-label="折叠项目侧栏"
            onClick={() => toggleSide('left')}
          >
            <PanelLeftClose />
          </IconButton>
          <IconButton
            class="icon-button drawer-close"
            type="button"
            data-close-drawer
            onClick={() => closeDrawer()}
            aria-label="关闭项目侧栏"
          >
            <Icon name="close" />
          </IconButton>
        </div>
      </header>
      <nav class="mode-switch" aria-label="导航模式">
        <Link
          href="/"
          class="mode-tab"
          aria-current={(() => {
            header.version();
            return ui.surface.kind === 'session' ? 'page' : undefined;
          })()}
          onClick={(event) => {
            if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
            event.preventDefault();
            actions.showSessions();
          }}
        >
          项目
        </Link>
        <Link
          href="/board"
          class="mode-tab"
          aria-current={(() => {
            header.version();
            return ui.surface.kind === 'board' ? 'page' : undefined;
          })()}
          onClick={(event) => {
            if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
            event.preventDefault();
            actions.showBoard();
          }}
        >
          看板
        </Link>
        <Link
          href="/bots"
          class="mode-tab"
          aria-current={botMode() ? 'page' : undefined}
          onClick={(event) => {
            if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
            event.preventDefault();
            actions.showBots();
          }}
        >
          Bot
        </Link>
      </nav>
      <Button
        onClick={() => openCommandPalette()}
        id="show-commands"
        class="sidebar-search"
        type="button"
        title="搜索会话与命令"
      >
        <Icon name="search" />
        <span>搜索</span>
        <span class="shortcut-hint">{shortcutLabel('commandPalette')}</span>
      </Button>
      <Show
        when={botMode()}
        fallback={
          <ScrollArea
            role="navigation"
            onScroll={() => closeContextMenu(false)}
            ref={(element) => {
              viewport = element;
              preserveListMoves(element);
            }}
            id="project-list"
            aria-label="项目列表"
          >
            <RecentSessions />
            <SessionGroup
              preference="ash.sidebar.projects.collapsed"
              title="项目"
              onCollapse={() => setRangeVersion((version) => version + 1)}
              action={
                <IconButton
                  onClick={openProjectDialog}
                  id="add-project"
                  class="icon-button sidebar-add new-session"
                  type="button"
                  aria-label="添加项目"
                  tooltip="添加项目"
                >
                  <Icon name="plus" />
                </IconButton>
              }
            >
              <DragDropProvider>
                <ProjectList viewport={() => viewport} rangeVersion={rangeVersion()} />
              </DragDropProvider>
            </SessionGroup>
          </ScrollArea>
        }
      >
        <BotMenu />
      </Show>
      <div class="left-rail-footer">
        <Button
          onClick={() => openSettings()}
          id="show-settings"
          class="rail-link"
          type="button"
          title="打开全局设置"
        >
          <Icon name="settings" />
          设置
        </Button>
      </div>
    </Drawer>
  );
}
function BotMenu() {
  const manager = useBots();
  const selectedId = createMemo(() => {
    header.version();
    return ui.surface.kind === 'bots' ? ui.surface.rootId : undefined;
  });
  const selectedSessionRoot = createMemo(() => {
    header.version();
    return openedSession()?.root_id ?? openedSessionId();
  });
  return (
    <ScrollArea role="navigation" id="bot-list" aria-label="Bot 列表">
      <div class={styles.botHeading}>
        <h2>Bot 列表</h2>
        <IconButton
          class="icon-button"
          aria-label="刷新 Bot 与频道"
          tooltip="刷新 Bot 与频道"
          disabled={manager.listLoading() || manager.busy() || manager.channelsLoading()}
          onClick={() => {
            void manager.load();
            void manager.refreshChannels();
          }}
        >
          <Icon name="refresh" />
        </IconButton>
        <IconButton
          class="icon-button"
          aria-label="新建 Bot"
          tooltip="新建 Bot"
          disabled={!manager.loaded()}
          onClick={(event) => manager.setDialog({ kind: 'create', opener: event.currentTarget })}
        >
          <Icon name="plus" />
        </IconButton>
      </div>
      <Show when={manager.listError()}>
        <p class="form-error" role="alert">
          {manager.listError()}
        </p>
      </Show>
      <Show
        when={manager.loaded()}
        fallback={
          <Show when={manager.listLoading()}>
            <p class="empty-copy" role="status">
              正在加载 Bot…
            </p>
          </Show>
        }
      >
        <div class="session-list recent-sessions" ref={preserveListMoves}>
          <For each={manager.ids()} fallback={<p class="empty-copy">还没有 Bot。点击 + 新建 Bot。</p>}>
            {(id) => {
              const bot = () => manager.find(id)!;
              const selected = () => selectedId() === id;
              const hasUnread = () => {
                projects.version();
                return unread.has(id);
              };
              return (
                <div>
                  <div class="session-heading" classList={{ selected: selected() }}>
                    <Button
                      class="session-row"
                      classList={{ selected: selected() }}
                      type="button"
                      data-bot={id}
                      aria-current={
                        selected() && selectedSessionRoot() === id && !bot().threads.length
                          ? 'true'
                          : undefined
                      }
                      title={botName(bot())}
                      onClick={() => actions.openBot(bot().workspace, id)}
                    >
                      <span class="session-title" data-bot-name>
                        {botName(bot())}
                      </span>
                      <Show when={!botEnabled(bot())}>
                        <span class="session-state" role="img" aria-label="已停用" title="已停用">
                          <Icon name="stop" />
                        </span>
                      </Show>
                      <SessionStatus view={bot().session} unread={hasUnread()} />
                    </Button>
                  </div>
                  <div
                    class={`${styles.botSessions} session-list`}
                    role="group"
                    aria-label={`${botName(bot())} 的会话`}
                    ref={preserveListMoves}
                  >
                    <BotSessionRow
                      id={id}
                      label="网页"
                      selected={selected() && selectedSessionRoot() === id}
                      current={bot().threads.length > 0}
                      open={() => actions.openBot(bot().workspace, id)}
                    />
                    <For each={bot().threads.map((thread) => thread.session_id)}>
                      {(sessionId) => (
                        <BotSessionRow
                          id={sessionId}
                          label={bot().threads.find((thread) => thread.session_id === sessionId)!.name}
                          selected={selected() && selectedSessionRoot() === sessionId}
                          current
                          open={() => actions.openBot(bot().workspace, sessionId, id)}
                        />
                      )}
                    </For>
                  </div>
                </div>
              );
            }}
          </For>
        </div>
      </Show>
    </ScrollArea>
  );
}

function BotSessionRow(props: {
  id: string;
  label: string;
  selected: boolean;
  current: boolean;
  open: () => void;
}) {
  const status = () => {
    projects.version();
    return facts.sessions.get(props.id);
  };
  const hasUnread = () => {
    projects.version();
    return unread.has(props.id);
  };
  return (
    <div class="session-heading" classList={{ selected: props.selected }}>
      <Button
        class="session-row"
        classList={{ selected: props.selected }}
        type="button"
        data-bot-session={props.id}
        aria-current={props.selected && props.current ? 'true' : undefined}
        title={props.label}
        onClick={props.open}
      >
        <span class="session-title">{props.label}</span>
        <SessionStatus view={status()} unread={hasUnread()} />
      </Button>
    </div>
  );
}

function RecentSessions() {
  const range = createSessionLimit();
  let list: HTMLDivElement | undefined;
  const sessions = createMemo(() => {
    projects.version();
    return recentSessions();
  });
  const project = (id: string) => {
    projects.version();
    return projectRegistry.get(facts.sessions.get(id)!.project_id)!;
  };
  const visible = createMemo<string[]>((previous) => {
    const all = sessions();
    const ids = all.slice(0, range.limit()).map(({ id }) => id);
    const active = document.activeElement;
    const id = list?.contains(active)
      ? active?.closest<HTMLElement>('.session-row')?.dataset.session
      : undefined;
    // Retain the focused row's slot through activity updates. Focus alone does
    // not change list geometry while the user is clicking another row.
    if (id && !ids.includes(id) && all.some((session) => session.id === id)) {
      const index = previous.indexOf(id);
      if (index >= 0) ids.splice(index, 0, id);
    }
    return ids;
  }, []);
  return (
    <Show when={sessions().length}>
      <SessionGroup preference="ash.sidebar.recent.collapsed" title="最近" onCollapse={range.reset}>
        <div
          ref={(element) => {
            list = element;
            preserveListMoves(element);
          }}
          class="session-list recent-sessions"
        >
          <For each={visible()}>
            {(id) => <SessionNode id={id} project={project(id)} instance="recent" />}
          </For>
        </div>
        <Show when={visible().length < sessions().length}>
          <Button class="more-sessions" onClick={range.more}>
            更多会话
          </Button>
        </Show>
      </SessionGroup>
    </Show>
  );
}

function focusBeforeCollapse(content: HTMLElement | undefined, trigger: HTMLElement | undefined) {
  if (content?.contains(document.activeElement)) trigger?.focus();
}

// Keep pointer cancellation cleanup explicit; moving the title starts dragging without a hold delay.
function createProjectDragSensor(onCancel: () => void) {
  const [, dnd] = useDragDropContext()!;
  const sensor = 'project-pointer';
  let pending: { id: string | number; pointer: number; x: number; y: number; started: boolean } | undefined;
  const finish = (commit: boolean) => {
    if (!pending) return;
    const started = pending.started;
    pending = undefined;
    document.removeEventListener('pointermove', move);
    document.removeEventListener('pointerup', up);
    document.removeEventListener('pointercancel', cancel);
    document.removeEventListener('keydown', keydown, true);
    window.removeEventListener('blur', cancel);
    if (started) {
      if (!commit) onCancel();
      dnd.dragEnd();
      dnd.sensorEnd();
    }
  };
  const move = (event: PointerEvent) => {
    if (!pending || event.pointerId !== pending.pointer) return;
    if (!pending.started) {
      if (Math.hypot(event.clientX - pending.x, event.clientY - pending.y) < 10) return;
      if (projectOrderBusy()) {
        finish(false);
        return;
      }
      pending.started = true;
      dnd.sensorStart(sensor, { x: pending.x, y: pending.y });
      dnd.dragStart(pending.id);
    }
    event.preventDefault();
    dnd.sensorMove({ x: event.clientX, y: event.clientY });
  };
  const up = (event: PointerEvent) => {
    if (event.pointerId === pending?.pointer) finish(true);
  };
  const cancel = () => finish(false);
  const keydown = (event: KeyboardEvent) => {
    if (event.key !== 'Escape') return;
    event.preventDefault();
    event.stopPropagation();
    cancel();
  };
  onMount(() =>
    dnd.addSensor({
      id: sensor,
      activators: {
        pointerdown: (event, id) => {
          if (event.button !== 0 || pending || projectOrderBusy()) return;
          pending = { id, pointer: event.pointerId, x: event.clientX, y: event.clientY, started: false };
          document.addEventListener('pointermove', move, { passive: false });
          document.addEventListener('pointerup', up);
          document.addEventListener('pointercancel', cancel);
          document.addEventListener('keydown', keydown, true);
          window.addEventListener('blur', cancel);
        },
      },
    }),
  );
  onCleanup(() => {
    cancel();
    dnd.removeSensor(sensor);
  });
}

function ProjectList(props: { viewport: () => HTMLDivElement; rangeVersion: number }) {
  const [state, dnd] = useDragDropContext()!;
  const [before, setBefore] = createSignal<string | null | undefined>();
  const directories = createMemo(() => {
    projects.version();
    return ui.projects.map((project) => project.directory);
  });
  let cancelled = false;
  createProjectDragSensor(() => {
    cancelled = true;
  });
  const insertion = () => {
    const point = state.active.sensor?.coordinates.current;
    const viewport = props.viewport();
    const bounds = viewport.getBoundingClientRect();
    if (
      !point ||
      point.x < bounds.left ||
      point.x > bounds.right ||
      point.y < bounds.top ||
      point.y > bounds.bottom
    ) {
      setBefore(undefined);
      return;
    }
    const candidates = ui.projects.filter((project) => project.id !== state.active.draggableId);
    const target = candidates.find((project) => {
      const node = state.droppables[project.id]?.node;
      if (!node) return false;
      const rect = node.getBoundingClientRect();
      return point.y < rect.top + rect.height / 2;
    });
    setBefore(target?.id ?? null);
  };
  dnd.onDragStart(() => {
    cancelled = projectOrderBusy();
    closeContextMenu(false);
  });
  dnd.onDragMove(insertion);
  dnd.onDragEnd(({ draggable }) => {
    const target = before();
    const index = ui.projects.findIndex((project) => project.id === draggable.id);
    const next = ui.projects[index + 1]?.id ?? null;
    if (!cancelled && !projectOrderBusy() && target !== undefined && target !== next)
      void actions.reorderProject(String(draggable.id), target);
    setBefore(undefined);
  });
  createEffect(() => {
    if (!state.active.draggable) return;
    let frame = 0;
    const scroll = () => {
      const viewport = props.viewport();
      const point = state.active.sensor?.coordinates.current;
      if (point) {
        const bounds = viewport.getBoundingClientRect();
        if (
          point.x >= bounds.left &&
          point.x <= bounds.right &&
          point.y >= bounds.top &&
          point.y <= bounds.bottom
        ) {
          const edge = 40;
          const speed =
            point.y < bounds.top + edge
              ? -Math.min(12, (bounds.top + edge - point.y) / 3)
              : point.y > bounds.bottom - edge
                ? Math.min(12, (point.y - bounds.bottom + edge) / 3)
                : 0;
          if (speed) {
            viewport.scrollTop += speed;
            dnd.recomputeLayouts();
            insertion();
          }
        }
      }
      frame = requestAnimationFrame(scroll);
    };
    frame = requestAnimationFrame(scroll);
    onCleanup(() => {
      cancelAnimationFrame(frame);
    });
  });
  return (
    <>
      <div data-sidebar-projects ref={preserveListMoves} classList={{ [styles.dropEnd]: before() === null }}>
        <For
          each={directories()}
          fallback={
            <Show
              when={subscriptions.isReady({ kind: 'projects' })}
              fallback={
                <p class="empty-copy" role="status">
                  正在加载项目…
                </p>
              }
            >
              <p class="empty-copy">
                还没有打开的项目。
                <br />
                点击 + 添加一个项目目录。
              </p>
            </Show>
          }
        >
          {(directory) => (
            <ProjectGroup directory={directory} rangeVersion={props.rangeVersion} before={before()} />
          )}
        </For>
      </div>
      <DragOverlay
        class={styles.dragOverlay}
        style={{ transform: `translateY(${state.active.sensor?.coordinates.delta.y ?? 0}px)` }}
      >
        {(draggable) => (
          <span>{draggable ? projectName(projectRegistry.get(String(draggable.id))!) : ''}</span>
        )}
      </DragOverlay>
    </>
  );
}

function ProjectGroup(props: { directory: string; rangeVersion: number; before?: string | null }) {
  const project = createMemo(() => {
    projects.version();
    return [...projectRegistry.values()].find((project) => project.directory === props.directory)!;
  });
  const draggable = createDraggable(project().id);
  const droppable = createDroppable(project().id);
  const name = () => projectName(project());
  let suppressClick = false;
  createEffect(() => {
    if (draggable.isActiveDraggable) suppressClick = true;
  });
  let projectTrigger: HTMLButtonElement | undefined;
  let projectContent: HTMLDivElement | undefined;
  const [expanded, setExpanded] = createSignal(!projectCollapsed(props.directory));
  const range = createSessionLimit();
  createEffect(on(() => props.rangeVersion, range.reset));
  const changeExpanded = (value: boolean) => {
    if (!value) {
      focusBeforeCollapse(projectContent, projectTrigger);
      range.reset();
    }
    setExpanded(value);
    setProjectCollapsed(props.directory, !value);
  };
  const sessions = createMemo(() => {
    projects.version();
    return sessionsFor(project());
  });
  const visible = createMemo(() => {
    projects.version();
    header.version();
    const selected =
      ui.surface.kind === 'board' ? facts.sessions.get(previewSessionId() ?? '') : openedSession();
    return visibleSessionIds(
      sessions().map((s) => s.id),
      range.limit(),
      selected?.root_id ?? null,
      projectContent,
    );
  });
  const archiveBelow = (id: string, returnFocus: HTMLElement | null) => {
    const ordered = sessions();
    const index = ordered.findIndex((session) => session.id === id);
    if (index < 0) return;
    const target = {
      batch: {
        project_id: project().id,
        sessions: ordered.slice(index).map(({ id }) => ({
          session_id: id,
          expected_revision: facts.sessions.get(id)!.revision,
        })),
      },
      title: ordered[index].title,
      returnFocus,
      projectFocus: projectTrigger,
    };
    // Let the context menu close before moving focus into the confirmation.
    setTimeout(() => setArchiveBatchTarget(target), 0);
  };
  const listId = () => `project-sessions-${encodeURIComponent(props.directory)}`;
  return (
    <Collapsible
      as="section"
      class="project-group"
      classList={{
        [styles.dragging]: draggable.isActiveDraggable,
        [styles.dropBefore]: props.before === project().id,
      }}
      ref={droppable.ref}
      data-project-directory={props.directory}
      open={expanded()}
      onOpenChange={changeExpanded}
      forceMount
    >
      <RowMenu project={project()}>
        <div class="project-heading" data-project-menu={props.directory} ref={draggable.ref}>
          <Collapsible.Trigger
            ref={projectTrigger}
            data-project-drag={project().id}
            data-project-order-busy={projectOrderBusy()}
            onPointerDown={(event: PointerEvent) => {
              if (event.button !== 0) return;
              // Let Kobalte's parent trigger handle long-press and cancel it on movement.
              suppressClick = false;
              if (!projectOrderBusy()) draggable.dragActivators.onpointerdown?.(event);
            }}
            oncapture:click={(event: MouseEvent) => {
              if (suppressClick && event.detail !== 0) {
                event.preventDefault();
                event.stopPropagation();
              }
              suppressClick = false;
            }}
            onContextMenu={(event: MouseEvent) => {
              if (draggable.isActiveDraggable) {
                event.preventDefault();
                event.stopPropagation();
              }
            }}
            onKeyDown={(event: KeyboardEvent) => {
              if (['ArrowLeft', 'ArrowRight'].includes(event.key)) {
                event.preventDefault();
                changeExpanded(event.key === 'ArrowRight');
              }
            }}
            class="project-label"
            type="button"
            data-project-label={props.directory}
            aria-label={`${expanded() ? '折叠' : '展开'} ${name()}`}
            aria-description="拖动项目排序，或按 Shift+F10 打开菜单上移／下移"
            title={props.directory}
          >
            <FileIcon directory expanded={expanded()} />
            <span class="project-name">{name()}</span>
          </Collapsible.Trigger>
          <IconButton
            class="icon-button sidebar-add new-session"
            type="button"
            data-new={props.directory}
            onClick={() => actions.openProject(project())}
            aria-label={`在 ${name()} 中新建会话`}
            tooltip="新建会话"
          >
            <Icon name="plus" />
          </IconButton>
        </div>
      </RowMenu>
      <Collapsible.Content
        ref={(element) => {
          projectContent = element;
          preserveListMoves(element);
        }}
        class="session-list"
        id={listId()}
        hidden={!expanded()}
      >
        <For each={visible()}>
          {(id) => (
            <SessionNode
              project={project()}
              id={id}
              onArchiveBelow={
                subscriptions.isReady({ kind: 'project', project_id: project().id })
                  ? archiveBelow
                  : undefined
              }
            />
          )}
        </For>
        <Show when={sessions().length > visible().length}>
          <Button class="more-sessions" type="button" data-more={props.directory} onClick={range.more}>
            更多会话
          </Button>
        </Show>
      </Collapsible.Content>
    </Collapsible>
  );
}

function SessionNode(props: {
  project: Project;
  id: string;
  instance?: string;
  onArchiveBelow?: (id: string, returnFocus: HTMLElement | null) => void;
}) {
  const view = createMemo(() => {
    projects.version();
    return facts.sessions.get(props.id);
  });
  const children = createMemo(() => {
    projects.version();
    return sessionChildren(props.id)
      .map((id) => facts.sessions.get(id)!)
      .filter((session) => session.project_id === props.project.id)
      .sort(sessionOrder)
      .map((session) => session.id);
  });
  const selected = () => {
    projects.version();
    header.version();
    return (ui.surface.kind === 'board' ? previewSessionId() : openedSessionId()) === props.id;
  };
  const hasUnread = () => {
    projects.version();
    return unread.has(props.id);
  };
  const label = () => (view()?.parent_id ? view()?.name || 'Agent' : view()?.title || '新会话');
  const rowTitle = () => {
    const session = view();
    if (!session?.workspace_id || session.workspace_id === props.project.id) return label();
    const workspace = projectRegistry.get(session.workspace_id);
    return `${label()} · 工作区 ${workspace ? projectName(workspace) : session.workspace_id}`;
  };
  let agentTrigger: HTMLButtonElement | undefined;
  let agentContent: HTMLDivElement | undefined;
  const [expanded, setExpanded] = createSignal(agentExpanded(props.project.id, props.id));
  const changeExpanded = (value: boolean) => {
    if (!value) focusBeforeCollapse(agentContent, agentTrigger);
    setExpanded(value);
    setAgentExpanded(props.project.id, props.id, value);
  };
  // Mount descendants on first reveal, then retain their local expansion state.
  const mounted = createMemo((mounted) => mounted || expanded(), false);
  const selectionInTree = createMemo(() => {
    if (props.instance === 'recent') return;
    projects.version();
    header.version();
    let current =
      ui.surface.kind === 'board' ? facts.sessions.get(previewSessionId() ?? '') : openedSession();
    const id = current?.id;
    while (current?.parent_id) {
      if (current.parent_id === props.id) return id;
      current = facts.sessions.get(current.parent_id) ?? null;
    }
    return undefined;
  });
  // Reveal the selected Agent's ancestors in its project, without expanding the Recent copy.
  createEffect(
    on(selectionInTree, (value) => {
      if (value) setExpanded(true);
    }),
  );
  const listId = () => `session-agents-${props.instance ? `${props.instance}-` : ''}${props.id}`;
  return (
    <Collapsible class="session-node" open={expanded()} onOpenChange={changeExpanded} forceMount>
      <RowMenu project={props.project} session={props.id} onArchiveBelow={props.onArchiveBelow}>
        <div class="session-heading" classList={{ selected: selected() }}>
          <Button
            onClick={() => actions.navigate(props.project, props.id)}
            class="session-row"
            classList={{ selected: selected() }}
            type="button"
            data-session={props.id}
            data-project={props.project.directory}
            aria-haspopup="menu"
            aria-current={selected() ? 'true' : undefined}
            title={rowTitle()}
          >
            <span class="session-title">{label()}</span>
            <SessionStatus view={view()} unread={hasUnread()} />
          </Button>
          <Show when={children().length}>
            <Tooltip content={`${expanded() ? '收起' : '展开'}子 Agent（${children().length}）`}>
              <TooltipTrigger
                as={Collapsible.Trigger}
                ref={agentTrigger}
                class="icon-button agent-expand"
                type="button"
                aria-label={`${expanded() ? '收起' : '展开'} ${label()} 的子 Agent`}
              >
                <Icon name="chevron" />
              </TooltipTrigger>
            </Tooltip>
          </Show>
        </div>
      </RowMenu>
      <Collapsible.Content
        ref={(element) => {
          agentContent = element;
          preserveListMoves(element);
        }}
        id={listId()}
        class="agent-list"
        role="group"
        aria-label={`${label()} 的子 Agent`}
        hidden={!expanded()}
      >
        <Show when={mounted()}>
          <For each={children()}>
            {(id) => <SessionNode project={props.project} id={id} instance={props.instance} />}
          </For>
        </Show>
      </Collapsible.Content>
    </Collapsible>
  );
}
