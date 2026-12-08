import { preserveListMoves } from '../list-moves';
import { TextField } from '@kobalte/core/text-field';
import { Button } from '@kobalte/core/button';
import { createEffect, createMemo, For, onCleanup, Show } from 'solid-js';
import { actions } from '../actions';
import { boardCardStatus, filterAgents } from '../board';
import { boardFilters, boardStatus, boardStatuses } from '../pane-state';
import {
  facts,
  header,
  phaseLabel,
  previewSessionId,
  projectName,
  projectRegistry,
  projects,
  statusLine,
  ui,
  unread,
  sessionCounts,
  sessionDescendantCounts,
  type DescendantCounts,
  visibleSessionIds,
} from '../store';
import { rpc } from '../rpc';
import { subscriptions } from '../subscriptions';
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
import { RowMenu, closeContextMenu } from './context-menu';
import { SessionGroup } from './session-group';

function filters() {
  header.version();
  projects.version();
  return boardFilters();
}

export function BoardLayout() {
  return (
    <>
      <main id="main-content" class="center-workspace" tabIndex="-1">
        <AgentBoard />
      </main>
      <BoardPanel />
    </>
  );
}

function AgentBoard() {
  const roots = createMemo(() => {
    projects.version();
    const { showChildren, projectId } = filters();
    if (!showChildren) return '';
    return [...facts.sessions.values()]
      .filter(
        (row) =>
          !row.parent_id && row.child_count && !row.archived && (!projectId || row.project_id === projectId),
      )
      .map((row) => row.id)
      .sort()
      .join(' ');
  });
  createEffect(() => {
    const ids = roots();
    if (!ids) return;
    const demand = ids.split(' ').map((id) => subscriptions.retainCollaboration(id));
    let active = true;
    onCleanup(() => {
      active = false;
      for (const entry of demand) entry.release();
    });
    void (async () => {
      for (const entry of demand) {
        if (!active) return;
        await entry.ready.catch((error) => subscriptions.detailError(error));
      }
    })();
  });
  const position = { top: 0 };
  try {
    position.top = Number(sessionStorage.getItem('ash.board.scroll') || 0);
  } catch {
    /* Reading position is optional when browser storage is unavailable. */
  }
  const ids = createMemo(() => {
    projects.version();
    return filterAgents(
      [...facts.sessions.values()].filter((session) => {
        const project = projectRegistry.get(session.project_id);
        return project && !project.archived;
      }),
      filters(),
    );
  });
  const directoryScopes = createMemo(() => {
    projects.version();
    return [
      { kind: 'projects' as const },
      ...ui.projects.map((project) => ({ kind: 'project' as const, project_id: project.id })),
    ];
  });
  const directoryFailed = createMemo(() => directoryScopes().some((scope) => subscriptions.isFailed(scope)));
  const directoryPending = createMemo(() => directoryScopes().some((scope) => !subscriptions.isReady(scope)));
  const loading = createDelayedLoading(
    () => rpc.connected && directoryPending() && !directoryFailed() && !ids().length,
  );
  const ticking = createMemo(() => ids().some((id) => !!facts.sessions.get(id)?.active_started_at));
  const now = createClock(ticking);
  return (
    <section class="board-list" aria-label="看板">
      <header class="board-header">
        <SidebarToggle side="left" />
        <h1>看板</h1>
        <Show when={ids().length || (!directoryPending() && !directoryFailed())}>
          <span class="board-count" aria-label={`${ids().length} 个 Agent`}>
            {ids().length}
          </span>
        </Show>
        <Show when={!rpc.connected}>
          <span class="board-stale" role="status">
            已断线，状态可能过期
          </span>
        </Show>
        <SidebarToggle side="right" />
      </header>
      <BoardFilters />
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
        <Show when={!ids().length}>
          <Show
            when={!directoryPending() && !directoryFailed()}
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
        <BoardGroups ids={ids()} now={now} />
      </ScrollArea>
    </section>
  );
}

function BoardGroups(props: { ids: string[]; now: () => number }) {
  const descendants = createMemo(sessionDescendantCounts);
  const range = createSessionLimit();
  const recent = () => {
    header.version();
    return visibleSessionIds(props.ids, range.limit(), previewSessionId());
  };
  const counts = (ids: readonly string[]) => {
    projects.version();
    return sessionCounts(ids.map((id) => facts.sessions.get(id)!));
  };
  const groups = createMemo(() => {
    projects.version();
    const state = filters();
    return ui.projects
      .filter((p) => !state.projectId || p.id === state.projectId)
      .filter(
        (p) =>
          (!state.query.trim() && state.status === 'all') ||
          props.ids.some((key) => facts.sessions.get(key)?.project_id === p.id),
      )
      .map((p) => p.id);
  });
  return (
    <div ref={preserveListMoves}>
      <Show when={props.ids.length}>
        <SessionGroup
          preference="ash.board.recent.collapsed"
          title="最近"
          icon={<Icon name="message" />}
          onCollapse={range.reset}
          {...counts(props.ids)}
        >
          <div ref={preserveListMoves} class="agent-cards" data-board-recent>
            <For each={recent()}>
              {(id) => <AgentCard id={id} now={props.now} descendants={descendants().get(id)} />}
            </For>
          </div>
          <Show when={recent().length < props.ids.length}>
            <Button class="more-sessions" onClick={range.more}>
              更多会话
            </Button>
          </Show>
        </SessionGroup>
      </Show>
      <For each={groups()}>
        {(id) => {
          const range = createSessionLimit();
          const project = () => {
            projects.version();
            return projectRegistry.get(id)!;
          };
          const ids = () => props.ids.filter((key) => facts.sessions.get(key)?.project_id === id);
          const visible = () => {
            header.version();
            return visibleSessionIds(ids(), range.limit(), previewSessionId());
          };
          return (
            <SessionGroup
              preference={`ash.board.project.${id}.collapsed`}
              title={projectName(project())}
              icon={<Icon name="folder" />}
              onCollapse={range.reset}
              headingMenu={(heading) => (
                <RowMenu project={project()}>
                  <div class="board-project-heading">{heading}</div>
                </RowMenu>
              )}
              action={
                <IconButton
                  class="icon-button board-new-session"
                  type="button"
                  data-new={project().directory}
                  onClick={() => actions.openProject(project())}
                  aria-label={`在 ${projectName(project())} 中新建会话`}
                  tooltip="新建会话"
                >
                  <Icon name="plus" />
                </IconButton>
              }
              {...counts(ids())}
            >
              <div ref={preserveListMoves} class="agent-cards" data-board-project={id}>
                <For each={visible()}>
                  {(key) => <AgentCard id={key} now={props.now} descendants={descendants().get(key)} />}
                </For>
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

function BoardFilters() {
  const state = createMemo(() => filters());
  const choices = createMemo(() => {
    projects.version();
    return [
      { value: '', label: '全部项目' },
      ...ui.projects.map((project) => ({ value: project.id, label: projectName(project) })),
    ];
  });
  const statuses = Object.entries(boardStatuses).map(([value, label]) => ({ value, label }));
  return (
    <div class="board-filters">
      <SelectField
        variant="filter"
        label="项目筛选"
        options={choices()}
        value={state().projectId ?? ''}
        onChange={(value) => actions.filterBoard({ projectId: value || null })}
      />
      <TextField
        class="board-search"
        value={state().query}
        onChange={(query) => actions.filterBoard({ query })}
      >
        <TextField.Label class="sr-only">搜索 Agent</TextField.Label>
        <TextField.Input class="text-input" placeholder="搜索" />
      </TextField>
      <SelectField
        variant="filter"
        label="状态筛选"
        options={statuses}
        value={state().status}
        onChange={(value) => actions.filterBoard({ status: boardStatus(value) })}
      />
      <CheckField
        class="board-child-toggle"
        label="显示子 Agent"
        checked={state().showChildren}
        onChange={(showChildren) => actions.filterBoard({ showChildren })}
      >
        显示子 Agent
      </CheckField>
    </div>
  );
}

function AgentCard(props: { id: string; now: () => number; descendants?: DescendantCounts }) {
  const hasChildren = createMemo(() => {
    projects.version();
    const row = facts.sessions.get(props.id);
    return !!row?.child_count && !row.parent_id;
  });
  createEffect(() => {
    if (!hasChildren()) return;
    const demand = subscriptions.retainCollaboration(props.id);
    void demand.ready.catch((error) => subscriptions.detailError(error));
    onCleanup(demand.release);
  });
  const session = createMemo(() => {
    projects.version();
    return facts.sessions.get(props.id);
  });
  const name = () => {
    const current = session();
    return current?.parent_id ? current.name || 'Agent' : current?.title || '新会话';
  };
  const selected = () => {
    header.version();
    return previewSessionId() === props.id;
  };
  const hasUnread = () => {
    projects.version();
    return unread.has(props.id);
  };
  const status = () => boardCardStatus(session()!);
  const open = () => {
    void actions.previewSession(props.id);
  };
  return (
    <Show when={session()}>
      {(view) => (
        <RowMenu project={projectRegistry.get(view().project_id)!} session={props.id}>
          <article
            class="agent-card"
            classList={{ selected: selected() }}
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
              open();
            }}
          >
            <div class="agent-card-heading">
              <Button
                type="button"
                class="agent-card-title"
                aria-haspopup="menu"
                aria-current={selected() ? 'true' : undefined}
                onClick={open}
              >
                <span title={name()}>{name()}</span>
              </Button>
              <span class="agent-card-status" data-status={status().kind} title={statusLine(view())}>
                <Show when={status().kind === 'running'} fallback={<Icon name={status().icon} />}>
                  <span class="agent-status-dot" aria-hidden="true" />
                </Show>
                {status().kind === 'running' ? phaseLabel(view()) : status().label}
              </span>
              <Show when={hasUnread()}>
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
                <Show when={view().active_turn_id && view().active_started_at}>
                  {(startedAt) => (
                    <span class="agent-card-elapsed" title="本轮已执行时间，包含工具执行和等待">
                      已执行 {formatDuration(Math.max(0, props.now() - Date.parse(startedAt())))}
                    </span>
                  )}
                </Show>
                <Show when={props.descendants}>
                  {(counts) => (
                    <span class="agent-card-children" title="全部未归档后代 Agent，包含嵌套子级">
                      子 Agent {counts().total}
                      <Show when={counts().running}> · 运行 {counts().running}</Show>
                    </span>
                  )}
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
        </RowMenu>
      )}
    </Show>
  );
}
