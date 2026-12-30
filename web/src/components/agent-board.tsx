import { preserveListMoves } from '../list-moves';
import { TextField } from '@kobalte/core/text-field';
import { Button } from '@kobalte/core/button';
import { createMemo, createSignal, For, Show, type Accessor } from 'solid-js';
import { boardCardStatus, filterAgents, type BoardFilters as Filters, type BoardSession } from '../board';
import { boardFilters, boardStatus, boardStatuses, saveBoardFilters } from '../pane-state';
import { projectName, sessionLabel, visibleSessionIds } from '../store';
import type { SessionWorkspace } from '../session-workspace';
import type { SessionSummary } from '../session-wire';
import { boardPath, boardProjectPath } from '../navigation';
import { createDelayedLoading } from '../delayed-loading';
import { shortNumber, formatDuration } from '../format';
import { createClock } from '../clock';
import { StepPreview } from './step-preview';
import { BoardPanel } from './board-panel';
import { SidebarToggle } from './sidebar-toggle';
import { ScrollArea } from './scroll-area';
import { SelectField } from './select-field';
import { CheckField } from './check-field';
import { createSessionLimit } from '../sidebar-state';
import { Icon } from './icon';
import { IconButton } from './icon-button';
import { revealRight } from '../layout';
import type { Project } from '../protocol';
import { closeContextMenu, RowMenu, type RowMenuAction } from './context-menu';
import { SessionGroup } from './session-group';

export function BoardLayout(props: {
  workspace: SessionWorkspace;
  sessionMenu: (id: string) => readonly RowMenuAction[];
  projectMenu: (project: Project) => readonly RowMenuAction[];
  unread: (id: string) => boolean;
}) {
  const preview = (path: string) => {
    props.workspace.panel().select('conversation');
    revealRight();
    props.workspace.open(path);
  };
  return (
    <>
      <main id="main-content" class="center-workspace" tabIndex="-1">
        <AgentBoard
          workspace={props.workspace}
          sessionMenu={props.sessionMenu}
          projectMenu={props.projectMenu}
          unread={props.unread}
          preview={preview}
        />
      </main>
      <BoardPanel workspace={props.workspace} />
    </>
  );
}

function AgentBoard(props: {
  preview: (path: string) => void;
  workspace: SessionWorkspace;
  sessionMenu: (id: string) => readonly RowMenuAction[];
  projectMenu: (project: Project) => readonly RowMenuAction[];
  unread: (id: string) => boolean;
}) {
  const workspace = props.workspace;
  const [filters, setFilters] = createSignal(boardFilters());
  const changeFilters = (patch: Partial<Filters>) => {
    const next = { ...filters(), ...patch };
    setFilters(next);
    saveBoardFilters(next);
  };
  const position = { top: 0 };
  try {
    position.top = Number(sessionStorage.getItem('ash.board.scroll') || 0);
  } catch {
    /* Reading position is optional when browser storage is unavailable. */
  }
  const projects = createMemo(() => workspace.projects().filter((project) => !project.archived));
  const rows = createMemo(() => {
    const active = new Set(projects().map((project) => project.id));
    const state = filters();
    const projectId = state.projectId && active.has(state.projectId) ? state.projectId : null;
    if (!state.showChildren && state.status === 'all' && !state.query.trim())
      return workspace
        .directory()
        .roots.filter((row) => (projectId ? row.project_id === projectId : active.has(row.project_id)));
    return filterAgents(
      workspace.boardSessions().filter((row) => active.has(row.project_id)),
      { ...state, projectId },
    );
  });
  const pending = () => !workspace.ready();
  const loading = createDelayedLoading(() => pending() && !workspace.alert() && !rows().length);
  const ticking = createMemo(() => rows().some((row) => !!row.active_started_at));
  const now = createClock(ticking);
  return (
    <section class="board-list" aria-label="看板">
      <header class="board-header" data-tauri-drag-region="deep">
        <SidebarToggle side="left" />
        <h1>看板</h1>
        <Show when={rows().length || !pending()}>
          <span class="board-count" aria-label={`${rows().length} 个 Agent`}>
            {rows().length}
          </span>
        </Show>
        <Show when={pending() && workspace.alert()}>
          <span class="board-stale" role="status">
            {workspace.alert()}
          </span>
        </Show>
        <SidebarToggle side="right" />
      </header>
      <BoardFilters workspace={workspace} filters={filters} change={changeFilters} />
      <ScrollArea
        class="board-scroll"
        onScroll={(event) => {
          closeContextMenu(false);
          try {
            sessionStorage.setItem('ash.board.scroll', String(event.currentTarget.scrollTop));
          } catch {
            /* Scrolling remains usable when its position cannot be persisted. */
          }
        }}
        position={position}
      >
        <Show when={!rows().length}>
          <Show
            when={!pending()}
            fallback={
              <Show when={loading()}>
                <p class="empty-copy" role="status">
                  正在加载 Agent…
                </p>
              </Show>
            }
          >
            <p class="empty-copy">没有符合筛选的未归档 Agent。</p>
          </Show>
        </Show>
        <BoardGroups
          rows={rows()}
          now={now}
          workspace={workspace}
          filters={filters}
          projects={projects}
          sessionMenu={props.sessionMenu}
          projectMenu={props.projectMenu}
          unread={props.unread}
          preview={props.preview}
        />
      </ScrollArea>
    </section>
  );
}

function BoardGroups(props: {
  preview: (path: string) => void;
  rows: readonly Pick<BoardSession, 'id' | 'project_id' | 'status'>[];
  now: Accessor<number>;
  workspace: SessionWorkspace;
  filters: Accessor<Filters>;
  projects: () => readonly Project[];
  sessionMenu: (id: string) => readonly RowMenuAction[];
  projectMenu: (project: Project) => readonly RowMenuAction[];
  unread: (id: string) => boolean;
}) {
  const range = createSessionLimit();
  const selected = props.workspace.sessionId;
  const children = () => props.workspace.directory().children;
  const ids = createMemo(() => props.rows.map((row) => row.id));
  const recent = () => visibleSessionIds(ids(), range.limit(), selected() ?? null);
  const byProject = createMemo(() => {
    const groups = new Map<string, { ids: string[]; running: number }>();
    for (const row of props.rows) {
      let group = groups.get(row.project_id);
      if (!group) {
        group = { ids: [], running: 0 };
        groups.set(row.project_id, group);
      }
      group.ids.push(row.id);
      if (row.status !== 'idle') group.running++;
    }
    return groups;
  });
  const groups = createMemo(() => {
    const state = props.filters();
    const projectId = props.projects().some(({ id }) => id === state.projectId) ? state.projectId : null;
    return props
      .projects()
      .filter(
        ({ id }) =>
          (!projectId || projectId === id) &&
          ((!state.query.trim() && state.status === 'all') || byProject().has(id)),
      )
      .map(({ id }) => id);
  });
  const card = (id: string) => {
    const content = (
      <AgentCard
        row={() => props.workspace.lookup(id)}
        now={props.now}
        selected={selected() === id}
        unread={props.unread(id)}
        childCount={children().get(id)?.length ?? 0}
        open={() => props.preview(boardPath(id))}
      />
    );
    return props.workspace.lookup(id)?.parent_id === null ? (
      <RowMenu label="会话操作" actions={props.sessionMenu(id)}>
        {content}
      </RowMenu>
    ) : (
      content
    );
  };
  return (
    <div ref={preserveListMoves}>
      <Show when={ids().length}>
        <SessionGroup
          preference="ash.board.recent.collapsed"
          title="最近"
          icon={<Icon name="message" />}
          onCollapse={range.reset}
          running={props.rows.filter((row) => row.status !== 'idle').length}
          unread={ids().filter(props.unread).length}
        >
          <div ref={preserveListMoves} class="agent-cards" data-board-recent>
            <For each={recent()}>{card}</For>
          </div>
          <Show when={recent().length < ids().length}>
            <Button class="more-sessions" onClick={range.more}>
              更多会话
            </Button>
          </Show>
        </SessionGroup>
      </Show>
      <For each={groups()}>
        {(id) => {
          const range = createSessionLimit();
          const project = () => props.projects().find((row) => row.id === id)!;
          const ids = () => byProject().get(id)?.ids ?? [];
          const visible = () => visibleSessionIds(ids(), range.limit(), selected() ?? null);
          return (
            <SessionGroup
              preference={`ash.board.project.${id}.collapsed`}
              title={projectName(project())}
              icon={<Icon name="folder" />}
              onCollapse={range.reset}
              headingMenu={(heading) => (
                <RowMenu label="项目操作" actions={props.projectMenu(project())}>
                  <div class="board-project-heading">{heading}</div>
                </RowMenu>
              )}
              action={
                <IconButton
                  class="icon-button board-new-session"
                  type="button"
                  data-new={project().directory}
                  onClick={() => props.preview(boardProjectPath(id))}
                  aria-label={`在 ${projectName(project())} 中新建会话`}
                  tooltip="新建会话"
                >
                  <Icon name="plus" />
                </IconButton>
              }
              running={byProject().get(id)?.running ?? 0}
              unread={ids().filter(props.unread).length}
            >
              <div ref={preserveListMoves} class="agent-cards" data-board-project={id}>
                <For each={visible()}>{card}</For>
              </div>
              <Show when={visible().length < ids().length}>
                <Button class="more-sessions" onClick={range.more}>
                  更多会话
                </Button>
              </Show>
            </SessionGroup>
          );
        }}
      </For>
    </div>
  );
}

function BoardFilters(props: {
  workspace: SessionWorkspace;
  filters: Accessor<Filters>;
  change: (patch: Partial<Filters>) => void;
}) {
  const state = props.filters;
  const choices = createMemo(() => [
    { value: '', label: '全部项目' },
    ...props.workspace
      .projects()
      .filter((project) => !project.archived)
      .map((project) => ({ value: project.id, label: projectName(project) })),
  ]);
  const statuses = Object.entries(boardStatuses).map(([value, label]) => ({ value, label }));
  return (
    <div class="board-filters">
      <SelectField
        variant="filter"
        label="项目筛选"
        options={choices()}
        value={choices().some(({ value }) => value === state().projectId) ? state().projectId! : ''}
        onChange={(value) => props.change({ projectId: value || null })}
      />
      <TextField class="board-search" value={state().query} onChange={(query) => props.change({ query })}>
        <TextField.Label class="sr-only">搜索 Agent</TextField.Label>
        <TextField.Input class="text-input" placeholder="搜索" />
      </TextField>
      <SelectField
        variant="filter"
        label="状态筛选"
        options={statuses}
        value={state().status}
        onChange={(value) => props.change({ status: boardStatus(value) })}
      />
      <CheckField
        class="board-child-toggle"
        label="显示子 Agent"
        checked={state().showChildren}
        onChange={(showChildren) => props.change({ showChildren })}
      >
        显示子 Agent
      </CheckField>
    </div>
  );
}

function AgentCard(props: {
  row: Accessor<SessionSummary | undefined>;
  now: Accessor<number>;
  selected: boolean;
  unread: boolean;
  childCount: number;
  open: () => void;
}) {
  return (
    <Show when={props.row()}>
      {(view) => {
        const name = () => sessionLabel(view());
        const status = createMemo(() => boardCardStatus(view()));
        const label = () =>
          status().kind === 'running' && view().current_step?.body.kind === 'summary'
            ? '正在压缩'
            : status().label;
        return (
          <article
            class="agent-card"
            classList={{ selected: props.selected }}
            data-session={view().id}
            data-status={status().kind}
            onClick={(event) => {
              if (
                event.defaultPrevented ||
                event.button !== 0 ||
                event.metaKey ||
                event.ctrlKey ||
                event.shiftKey ||
                event.altKey
              )
                return;
              if (
                (event.target as Element).closest(
                  'button, a, input, textarea, summary, .scroll-track, [role="button"], [contenteditable="true"]',
                )
              )
                return;
              const selection = window.getSelection();
              if (selection && !selection.isCollapsed && event.currentTarget.contains(selection.anchorNode))
                return;
              props.open();
            }}
          >
            <div class="agent-card-heading">
              <Button
                type="button"
                class="agent-card-title"
                aria-haspopup={view().parent_id === null ? 'menu' : undefined}
                aria-current={props.selected ? 'true' : undefined}
                onClick={props.open}
              >
                <span title={name()}>{name()}</span>
              </Button>
              <span class="agent-card-status" data-status={status().kind} title={label()}>
                <Show when={status().kind === 'running'} fallback={<Icon name={status().icon} />}>
                  <span class="agent-status-dot" aria-hidden="true" />
                </Show>
                {label()}
              </span>
              <Show when={props.unread}>
                <span class="card-unread" aria-label="有未读结果">
                  <Icon name="bell" />
                  未读
                </span>
              </Show>
            </div>
            <div class="agent-step">
              <Show when={view().current_step} fallback={<span class="agent-empty">暂无输出</span>}>
                <StepPreview preview={view().current_step!} />
              </Show>
            </div>
            <div class="agent-card-footer">
              <div class="agent-card-meta">
                <Show when={view().model}>
                  <span class="agent-card-model" title={view().model}>
                    {view().model.split('/').at(-1)}
                  </span>
                </Show>
                <Show when={view().status !== 'idle' && view().active_started_at}>
                  {(startedAt) => (
                    <span class="agent-card-elapsed" title="本轮已执行时间，包含工具执行和等待">
                      已执行 {formatDuration(Math.max(0, props.now() - Date.parse(startedAt())))}
                    </span>
                  )}
                </Show>
                <Show when={props.childCount}>
                  <span class="agent-card-children" title="直属子 Agent">
                    子 Agent {props.childCount}
                  </span>
                </Show>
                <Show when={view().queued}>
                  <span>排队 {view().queued}</span>
                </Show>
                <Show when={view().usage.output_tokens}>
                  <span title={`会话累计输出 ${view().usage.output_tokens.toLocaleString()} tokens`}>
                    {shortNumber(view().usage.output_tokens)} tok
                  </span>
                </Show>
              </div>
            </div>
          </article>
        );
      }}
    </Show>
  );
}
