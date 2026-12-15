import { preserveListMoves } from '../list-moves';
import { ScrollArea } from './scroll-area';
import { Collapsible } from '@kobalte/core/collapsible';
import { Drawer } from './drawer';
import { closeContextMenu, RowMenu, type RowMenuAction } from './context-menu';
import { closeDrawer, openProjectDialog, openSettings, openCommandPalette } from '../overlays';
import { Button } from '@kobalte/core/button';
import { Link } from '@kobalte/core/link';
import {
  createEffect,
  createUniqueId,
  createMemo,
  createSignal,
  For,
  on,
  onCleanup,
  onMount,
  Show,
  type Accessor,
  type JSX,
} from 'solid-js';
import {
  DragDropProvider,
  DragOverlay,
  createDraggable,
  createDroppable,
  useDragDropContext,
} from '@thisbeyond/solid-dnd';
import { projectName, visibleSessionIds } from '../store';
import { boardPath, botsPath } from '../navigation';
import { catalogSessionOrder } from '../board';
import { catalogChildren } from '../session-catalog';
import { createDelayedLoading } from '../delayed-loading';
import type { Project } from '../protocol';
import { SessionCounts, SessionGroup } from './session-group';
import { Icon } from './icon';
import { SessionStatus } from './session-status';
import { IconButton } from './icon-button';
import { FileIcon } from './file-icon';
import { Brand } from './brand';
import styles from './sidebar.module.css';
import { toggleSide } from '../layout';
import { projectCollapsed, createSessionLimit, setProjectCollapsed } from '../sidebar-state';
import { shortcutLabel } from '../shortcuts';
import { PanelLeftClose } from 'lucide-solid';

type SidebarSession = {
  id: string;
  project_id: string;
  parent_id: string | null;
  title: string | null;
  name: string;
  archived: boolean;
  updated_at: string;
  status: 'idle' | 'running' | 'stopping';
};

export type SidebarDirectory = {
  projects: Accessor<readonly Project[]>;
  sessions: Accessor<readonly SidebarSession[]>;
  ready: Accessor<boolean>;
  selected: Accessor<{ id?: string; rootId?: string } | undefined>;
  openProject: (project: Project) => void;
  openSession: (id: string) => void;
  sessionMenu: (
    id: string,
    batch?: { projectId: string; ids: readonly string[]; projectFocus?: HTMLElement },
  ) => readonly RowMenuAction[];
  projectMenu: (project: Project) => readonly RowMenuAction[];
  unread: (id: string) => boolean;
  reorderProject?: (id: string, before: string | null) => void;
  orderBusy?: Accessor<boolean>;
};

export function Sidebar(props: {
  directory: SidebarDirectory;
  mode: 'session' | 'board' | 'bots';
  openMode: (mode: 'session' | 'board' | 'bots') => void;
  botMenu?: JSX.Element;
  directoryActions?: JSX.Element;
}) {
  const directory = props.directory;
  const children = createMemo(() => catalogChildren(directory.sessions()));
  const modes = [
    { id: 'session', path: '/', label: '项目' },
    { id: 'board', path: boardPath(), label: '看板' },
    { id: 'bots', path: botsPath(), label: 'Bot' },
  ] as const;
  const [rangeVersion, setRangeVersion] = createSignal(0);
  let viewport!: HTMLDivElement;
  return (
    <SidebarFrame
      footer={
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
      }
    >
      <nav class="mode-switch" aria-label="导航模式">
        <For each={modes}>
          {(mode) => (
            <Link
              href={mode.path}
              class="mode-tab"
              aria-current={props.mode === mode.id ? 'page' : undefined}
              onClick={(event) => {
                if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
                event.preventDefault();
                if (props.mode !== mode.id) props.openMode(mode.id);
                else closeDrawer();
              }}
            >
              {mode.label}
            </Link>
          )}
        </For>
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
        when={props.mode === 'bots'}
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
            <RecentSessions directory={directory} childrenByParent={children} />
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
                <ProjectList
                  viewport={() => viewport}
                  rangeVersion={rangeVersion()}
                  directory={directory}
                  childrenByParent={children}
                />
              </DragDropProvider>
            </SessionGroup>
            {props.directoryActions}
          </ScrollArea>
        }
      >
        {props.botMenu}
      </Show>
    </SidebarFrame>
  );
}

/** Shared project rail and modal drawer; directory and actions come from the caller. */
export function SidebarFrame(props: { children: JSX.Element; footer: JSX.Element }) {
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
      {props.children}
      <div class="left-rail-footer">{props.footer}</div>
    </Drawer>
  );
}
type SidebarChildren = Accessor<ReadonlyMap<string, readonly string[]>>;

function RecentSessions(props: { directory: SidebarDirectory; childrenByParent: SidebarChildren }) {
  const range = createSessionLimit();
  let list: HTMLDivElement | undefined;
  const projects = createMemo(
    () =>
      new Map(
        props.directory
          .projects()
          .filter((project) => !project.archived)
          .map((project) => [project.id, project]),
      ),
  );
  const sessionIds = createMemo(() =>
    props.directory
      .sessions()
      .filter((row) => !row.archived && !row.parent_id && projects().has(row.project_id))
      .toSorted(catalogSessionOrder)
      .map(({ id }) => id),
  );
  const sessions = createMemo(() => new Map(props.directory.sessions().map((row) => [row.id, row])));
  const visible = createMemo(() =>
    visibleSessionIds(sessionIds(), range.limit(), props.directory.selected()?.rootId ?? null, list),
  );
  return (
    <Show when={sessionIds().length}>
      <SessionGroup
        preference="ash.sidebar.recent.collapsed"
        title="最近"
        onCollapse={range.reset}
        unread={sessionIds().filter(props.directory.unread).length}
      >
        <div
          ref={(element) => {
            list = element;
            preserveListMoves(element);
          }}
          class="session-list recent-sessions"
        >
          <For each={visible()}>
            {(id) => (
              <DirectorySessionRow
                id={id}
                row={() => sessions().get(id)!}
                project={projects().get(sessions().get(id)!.project_id)!}
                source={props.directory}
                childrenIds={props.childrenByParent().get(id)}
                bySession={sessions}
              />
            )}
          </For>
        </div>
        <Show when={visible().length < sessionIds().length}>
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
function createProjectDragSensor(onCancel: () => void, orderBusy: Accessor<boolean>) {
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
      if (orderBusy()) {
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
          if (event.button !== 0 || pending || orderBusy()) return;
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

function ProjectList(props: {
  viewport: () => HTMLDivElement;
  rangeVersion: number;
  directory: SidebarDirectory;
  childrenByParent: SidebarChildren;
}) {
  const [state, dnd] = useDragDropContext()!;
  const [before, setBefore] = createSignal<string | null | undefined>();
  const directory = props.directory;
  const ready = directory.ready;
  const loading = createDelayedLoading(() => !ready());
  const rows = createMemo(() => directory.projects().filter((project) => !project.archived));
  const groupedSessions = createMemo(() => {
    const grouped = new Map<string, SidebarSession[]>();
    for (const session of directory.sessions()) {
      if (session.archived || session.parent_id) continue;
      const group = grouped.get(session.project_id);
      if (group) group.push(session);
      else grouped.set(session.project_id, [session]);
    }
    for (const group of grouped.values()) group.sort(catalogSessionOrder);
    return grouped;
  });
  const byDirectory = createMemo(() => new Map(rows().map((row) => [row.directory, row])));
  const bySession = createMemo(() => new Map(directory.sessions().map((row) => [row.id, row])));
  const reorder = directory.reorderProject;
  const orderBusy = () => !ready() || !!directory.orderBusy?.();
  let cancelled = false;
  if (reorder)
    createProjectDragSensor(() => {
      cancelled = true;
    }, orderBusy);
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
    const candidates = rows().filter((project) => project.id !== state.active.draggableId);
    const target = candidates.find((project) => {
      const node = state.droppables[project.id]?.node;
      if (!node) return false;
      const rect = node.getBoundingClientRect();
      return point.y < rect.top + rect.height / 2;
    });
    setBefore(target?.id ?? null);
  };
  dnd.onDragStart(() => {
    cancelled = orderBusy();
    closeContextMenu(false);
  });
  dnd.onDragMove(insertion);
  dnd.onDragEnd(({ draggable }) => {
    const target = before();
    const index = rows().findIndex((project) => project.id === draggable.id);
    const next = rows()[index + 1]?.id ?? null;
    if (!cancelled && !orderBusy() && index >= 0 && target !== undefined && target !== next)
      reorder?.(String(draggable.id), target);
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
          each={[...byDirectory().keys()]}
          fallback={
            <Show
              when={ready()}
              fallback={
                <Show when={loading()}>
                  <p class="empty-copy" role="status">
                    正在加载项目…
                  </p>
                </Show>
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
            <ProjectGroup
              directory={directory}
              project={() => byDirectory().get(directory)!}
              source={props.directory}
              bySession={bySession}
              childrenByParent={props.childrenByParent}
              reorder={!!reorder}
              orderBusy={orderBusy}
              rangeVersion={props.rangeVersion}
              before={before()}
              groupedSessions={groupedSessions}
            />
          )}
        </For>
      </div>
      <DragOverlay
        class={styles.dragOverlay}
        style={{ transform: `translateY(${state.active.sensor?.coordinates.delta.y ?? 0}px)` }}
      >
        {(draggable) => (
          <span>{draggable ? projectName(rows().find((project) => project.id === draggable.id)!) : ''}</span>
        )}
      </DragOverlay>
    </>
  );
}

function ProjectGroup(props: {
  directory: string;
  project: Accessor<Project>;
  source: SidebarDirectory;
  bySession: Accessor<ReadonlyMap<string, SidebarSession>>;
  childrenByParent: SidebarChildren;
  reorder: boolean;
  orderBusy: Accessor<boolean>;
  rangeVersion: number;
  before?: string | null;
  groupedSessions: Accessor<ReadonlyMap<string, readonly { id: string; title: string | null }[]>>;
}) {
  const project = props.project;
  const source = props.source;
  const draggable = props.reorder ? createDraggable(project().id) : undefined;
  const droppable = props.reorder ? createDroppable(project().id) : undefined;
  const openProject = () => source.openProject(project());
  const name = () => projectName(project());
  let suppressClick = false;
  createEffect(() => {
    if (draggable?.isActiveDraggable) suppressClick = true;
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
  const sessions = () => props.groupedSessions().get(project().id) ?? [];

  const visible = createMemo(() =>
    visibleSessionIds(
      sessions().map((session) => session.id),
      range.limit(),
      source.selected()?.rootId ?? null,
      projectContent,
    ),
  );
  const listId = () => `project-sessions-${encodeURIComponent(props.directory)}`;
  const heading = () => (
    <div class="project-heading" data-project-menu={props.directory} ref={draggable?.ref}>
      <Collapsible.Trigger
        ref={projectTrigger}
        data-project-drag={props.reorder ? project().id : undefined}
        data-project-order-busy={props.reorder ? props.orderBusy() : undefined}
        onPointerDown={(event: PointerEvent) => {
          if (event.button !== 0) return;
          // Let Kobalte's parent trigger handle long-press and cancel it on movement.
          suppressClick = false;
          if (!props.orderBusy()) draggable?.dragActivators.onpointerdown?.(event);
        }}
        oncapture:click={(event: MouseEvent) => {
          if (suppressClick && event.detail !== 0) {
            event.preventDefault();
            event.stopPropagation();
          }
          suppressClick = false;
        }}
        onContextMenu={(event: MouseEvent) => {
          if (draggable?.isActiveDraggable) {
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
        aria-description={props.reorder ? '拖动项目排序' : undefined}
        title={props.directory}
      >
        <FileIcon directory expanded={expanded()} />
        <span class="project-name">{name()}</span>
        <SessionCounts
          unread={sessions().filter(({ id }) => source.unread(id)).length}
          running={sessions().filter(({ id }) => props.bySession().get(id)?.status !== 'idle').length}
        />
      </Collapsible.Trigger>
      <IconButton
        class="icon-button sidebar-add new-session"
        type="button"
        data-new={props.directory}
        onClick={openProject}
        aria-label={`在 ${name()} 中新建会话`}
        tooltip="新建会话"
      >
        <Icon name="plus" />
      </IconButton>
    </div>
  );
  return (
    <Collapsible
      as="section"
      class="project-group"
      classList={{
        [styles.dragging]: draggable?.isActiveDraggable,
        [styles.dropBefore]: props.before === project().id,
      }}
      ref={droppable?.ref}
      data-project-directory={props.directory}
      open={expanded()}
      onOpenChange={changeExpanded}
      forceMount
    >
      <RowMenu label="项目操作" actions={source.projectMenu(project())}>
        {heading()}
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
            <DirectorySessionRow
              id={id}
              row={() => props.bySession().get(id)!}
              project={project()}
              source={source}
              childrenIds={props.childrenByParent().get(id)}
              bySession={props.bySession}
              batch={{
                projectId: project().id,
                ids: sessions()
                  .slice(sessions().findIndex((session) => session.id === id))
                  .map((session) => session.id),
                projectFocus: projectTrigger,
              }}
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

function DirectorySessionRow(props: {
  id: string;
  project: Project;
  source: SidebarDirectory;
  row: Accessor<SidebarSession>;
  childrenIds?: readonly string[];
  bySession: Accessor<ReadonlyMap<string, SidebarSession>>;
  batch?: { projectId: string; ids: readonly string[]; projectFocus?: HTMLElement };
}) {
  const label = () => sessionLabel(props.row());
  const [expanded, setExpanded] = createSignal(false);
  const childListId = createUniqueId();
  const selectedChild = createMemo(() => {
    const id = props.source.selected()?.id;
    return id && props.childrenIds?.includes(id) ? id : undefined;
  });
  createEffect(
    on(selectedChild, (id) => {
      if (id) setExpanded(true);
    }),
  );
  return (
    <>
      <RowMenu label="会话操作" actions={props.source.sessionMenu(props.id, props.batch)}>
        <SessionRowButton
          id={props.id}
          directory={props.project.directory}
          current={props.source.selected()?.id}
          selected={props.source.selected()?.rootId === props.id}
          label={label()}
          busy={sessionBusy(props.row())}
          unread={props.source.unread(props.id)}
          open={() => props.source.openSession(props.id)}
          menu
        >
          <Show when={props.childrenIds?.length}>
            <Button
              class={styles.memberToggle}
              type="button"
              aria-label={`${expanded() ? '折叠' : '展开'} ${label()} 的子 Agent`}
              aria-expanded={expanded()}
              aria-controls={expanded() ? childListId : undefined}
              onClick={() => setExpanded(!expanded())}
            >
              <Icon name="chevron" />
            </Button>
          </Show>
        </SessionRowButton>
      </RowMenu>
      <Show when={expanded() && props.childrenIds?.length}>
        <div id={childListId} class={styles.memberList} ref={preserveListMoves}>
          <For each={props.childrenIds}>
            {(id) => {
              const row = () => props.bySession().get(id)!;
              return (
                <SessionRowButton
                  id={id}
                  directory={props.project.directory}
                  current={props.source.selected()?.id}
                  selected={props.source.selected()?.id === id}
                  label={sessionLabel(row())}
                  busy={sessionBusy(row())}
                  unread={props.source.unread(id)}
                  open={() => props.source.openSession(id)}
                />
              );
            }}
          </For>
        </div>
      </Show>
    </>
  );
}

function sessionLabel(row: SidebarSession) {
  return row.title || row.name || '新会话';
}

function sessionBusy(row: SidebarSession) {
  switch (row.status) {
    case 'running':
      return '运行中';
    case 'stopping':
      return '正在停止';
  }
}

function SessionRowButton(props: {
  id: string;
  directory: string;
  current?: string;
  selected: boolean;
  label: string;
  busy?: string;
  unread: boolean;
  open: () => void;
  menu?: boolean;
  children?: JSX.Element;
}) {
  return (
    <div class="session-heading" classList={{ selected: props.selected }}>
      <Button
        onClick={props.open}
        class="session-row"
        classList={{ selected: props.selected }}
        type="button"
        data-session={props.id}
        data-project={props.directory}
        aria-haspopup={props.menu ? 'menu' : undefined}
        aria-current={props.selected ? (props.current === props.id ? 'true' : 'location') : undefined}
        title={props.label}
      >
        <span class="session-title">{props.label}</span>
        <SessionStatus busy={props.busy} unread={props.unread} />
      </Button>
      {props.children}
    </div>
  );
}
