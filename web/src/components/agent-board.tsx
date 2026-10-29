import { TextField } from '@kobalte/core/text-field';
import { Button } from '@kobalte/core/button';
import { createMemo, For, Show } from 'solid-js';
import { actions } from '../actions';
import { filterAgents } from '../board';
import { agentStatus } from '../agent-status';
import { boardFilters, boardStatus, boardStatuses } from '../pane-state';
import {
  facts,
  header,
  outcomeLabel,
  phaseLabel,
  previewSessionId,
  projectName,
  projectRegistry,
  projects,
  statusLine,
  ui,
} from '../store';
import { rpc } from '../rpc';
import { shortNumber } from '../format';
import { inspect, ResourceHost } from '../inspector';
import { PartStep } from './step';
import { BoardPanel } from './board-panel';
import { SidebarToggle } from './sidebar-toggle';
import { ScrollArea } from './scroll-area';
import { SelectField } from './select-field';
import { CheckField } from './check-field';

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
  return (
    <section class="board-list" aria-label="Agent 看板">
      <header class="board-header">
        <SidebarToggle side="left" />
        <h1>Agent 看板</h1>
        <span class="board-count" aria-label={`${ids().length} 个 Agent`}>
          {ids().length}
        </span>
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
          try {
            sessionStorage.setItem('ash.board.scroll', String(event.currentTarget.scrollTop));
          } catch {
            /* Scrolling remains usable when its position cannot be persisted. */
          }
        }}
        position={position}
      >
        <Show when={ids().length} fallback={<p class="empty-copy">没有符合筛选的未归档 Agent。</p>}>
          <div class="agent-cards">
            <For each={ids()}>{(id) => <AgentCard id={id} />}</For>
          </div>
        </Show>
      </ScrollArea>
    </section>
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
        <TextField.Input placeholder="搜索" />
      </TextField>
      <SelectField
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

function AgentCard(props: { id: string }) {
  const session = createMemo(() => {
    projects.version();
    return facts.sessions.get(props.id);
  });
  const name = () => {
    const current = session();
    return current?.parent_id ? current.name || 'Agent' : current?.title || '新会话';
  };
  const context = () => {
    projects.version();
    const current = session();
    const project = current && projectRegistry.get(current.project_id);
    const root = current?.parent_id ? facts.sessions.get(current.root_id) : undefined;
    return [project && projectName(project), root?.title].filter(Boolean).join(' / ');
  };
  const selected = () => {
    header.version();
    return previewSessionId() === props.id;
  };
  const open = () => actions.previewSession(props.id);
  return (
    <Show when={session()}>
      {(view) => (
        <article
          class="agent-card"
          classList={{ selected: selected() }}
          data-session={view().id}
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
              aria-current={selected() ? 'true' : undefined}
              onClick={open}
            >
              <span title={name()}>{name()}</span>
            </Button>
            <span class="agent-card-status" data-status={agentStatus(view())} title={statusLine(view())}>
              {phaseLabel(view())}
            </span>
          </div>
          <div class="agent-card-context" title={context()}>
            {context()}
          </div>
          <ResourceHost.Provider
            value={(target) => {
              const preview = actions.previewSession(view().id);
              if (preview) inspect(preview.workspace, target);
            }}
          >
            <ScrollArea class="agent-step">
              <Show when={view().current_step} fallback={<span class="agent-empty">暂无输出</span>}>
                <PartStep
                  part={view().current_step ?? undefined}
                  live={!!view().active_message_id}
                  directory={projectRegistry.get(view().project_id)?.directory}
                />
              </Show>
            </ScrollArea>
          </ResourceHost.Provider>
          <span class="agent-card-meta">
            <Show when={view().model}>
              <span class="agent-card-model" title={view().model}>
                {view().model.split('/').at(-1)}
              </span>
            </Show>
            <Show when={outcomeLabel(view())}>
              <span classList={{ 'agent-card-error': view().last_result?.kind === 'failed' }}>
                {outcomeLabel(view())}
              </span>
            </Show>
            <Show when={view().queued}>
              <span>队列 {view().queued}</span>
            </Show>
            <Show when={view().usage.output_tokens}>
              <span>{shortNumber(view().usage.output_tokens)} tok</span>
            </Show>
          </span>
        </article>
      )}
    </Show>
  );
}
