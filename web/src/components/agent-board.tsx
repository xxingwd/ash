import { Button } from '@kobalte/core/button';
import { createMemo, createSignal, For, Show } from 'solid-js';
import { actions } from '../actions';
import { groupAgents } from '../board';
import { createMediaQuery } from '../media';
import { boardFilters, boardStatus, boardStatuses } from '../pane-state';
import {
  boardPreview,
  facts,
  header,
  previewSessionId,
  projectName,
  projectRegistry,
  projects,
  statusLine,
  ui,
} from '../store';
import { rpc } from '../rpc';
import { visitSession } from '../session-view';
import { Icon } from './icon';
import { SessionPane } from './session-pane';
import { PartStep } from './step';
import { previewWidth, resizePreview, savePreviewWidth } from '../layout';
import { shortNumber } from '../format';

function savedGroups() {
  try {
    const value = JSON.parse(sessionStorage.getItem('ash.board.groups') || '[]');
    return new Set<string>(Array.isArray(value) ? value.filter((item) => typeof item === 'string') : []);
  } catch {
    return new Set<string>();
  }
}
const collapsedGroups = savedGroups();
const [groupVersion, setGroupVersion] = createSignal(0);
function toggleGroup(id: string) {
  if (collapsedGroups.has(id)) collapsedGroups.delete(id);
  else collapsedGroups.add(id);
  try {
    sessionStorage.setItem('ash.board.groups', JSON.stringify([...collapsedGroups]));
  } catch {
    /* Optional local preferences. */
  }
  setGroupVersion((value) => value + 1);
}
function groupExpanded(id: string) {
  groupVersion();
  return !collapsedGroups.has(id);
}
function filters() {
  header.version();
  projects.version();
  return boardFilters();
}

export function AgentBoard() {
  const narrow = createMediaQuery('(max-width: 900px)');
  const previewId = createMemo(() => {
    header.version();
    return previewSessionId();
  });
  const groups = createMemo(() => {
    projects.version();
    const current = filters();
    const sessions = [...facts.sessions.values()].filter((session) => {
      const project = projectRegistry.get(session.project_id);
      return project && !project.archived && !session.archived;
    });
    return new Map(groupAgents(sessions, current).map((group) => [group.rootId, group.sessionIds]));
  });
  return (
    <div
      class="board-layout"
      classList={{ 'preview-open': !!previewId(), narrow: narrow() }}
      style={{ '--preview-width': `${previewWidth()}px` }}
    >
      <section class="board-list" aria-label="Agent 看板">
        <header class="board-header">
          <h1>Agent 看板</h1>
          <Show when={!rpc.connected}>
            <span class="board-stale" role="status">
              已断线，状态可能过期
            </span>
          </Show>
          <BoardFilters />
        </header>
        <div
          class="board-scroll"
          onScroll={(event) => {
            sessionStorage.setItem('ash.board.scroll', String(event.currentTarget.scrollTop));
          }}
          ref={(element) => {
            const saved = Number(sessionStorage.getItem('ash.board.scroll') || 0);
            if (saved) element.scrollTop = saved;
          }}
        >
          <Show when={groups().size} fallback={<p class="empty-copy">没有符合筛选的未归档 Agent。</p>}>
            <For each={[...groups().keys()]}>
              {(rootId) => <AgentGroup rootId={rootId} sessionIds={groups().get(rootId) ?? []} />}
            </For>
          </Show>
        </div>
      </section>
      <Show when={previewId()}>
        <PreviewResize />
        <BoardPreviewPane />
      </Show>
    </div>
  );
}

function AgentGroup(props: { rootId: string; sessionIds: string[] }) {
  const root = createMemo(() => {
    projects.version();
    return facts.sessions.get(props.rootId);
  });
  const name = () => {
    projects.version();
    const project = projectRegistry.get(root()?.project_id ?? '');
    return project ? projectName(project) : '项目';
  };
  return (
    <section class="agent-group" data-root={props.rootId}>
      <header class="agent-group-title">
        <Button
          type="button"
          class="group-toggle"
          aria-label="折叠或展开 Agent 组"
          aria-expanded={groupExpanded(props.rootId)}
          onClick={() => toggleGroup(props.rootId)}
        >
          <Icon name="chevron" />
        </Button>
        <span>{name()}</span>
        <span class="header-separator" aria-hidden="true">
          /
        </span>
        <span>{root()?.title || '新会话'}</span>
      </header>
      <Show when={groupExpanded(props.rootId)}>
        <div class="agent-cards">
          <For each={props.sessionIds}>{(id) => <AgentCard id={id} />}</For>
        </div>
      </Show>
    </section>
  );
}

function PreviewResize() {
  return (
    <div
      class="board-resize"
      role="separator"
      aria-orientation="vertical"
      aria-label="调整预览宽度"
      aria-valuemin={360}
      aria-valuemax={800}
      aria-valuenow={previewWidth()}
      tabIndex={0}
      onKeyDown={(event) => {
        const step = event.shiftKey ? 40 : 10;
        const widths: Partial<Record<string, number>> = {
          Home: 360,
          End: 800,
          ArrowLeft: previewWidth() + step,
          ArrowRight: previewWidth() - step,
        };
        const width = widths[event.key];
        if (width === undefined) return;
        event.preventDefault();
        resizePreview(width);
        savePreviewWidth();
      }}
      onPointerDown={(event) => {
        if (event.button !== 0) return;
        event.currentTarget.setPointerCapture(event.pointerId);
        event.currentTarget.dataset.x = String(event.clientX);
        event.currentTarget.dataset.width = String(previewWidth());
      }}
      onPointerMove={(event) => {
        if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
        const start = Number(event.currentTarget.dataset.x);
        const width = Number(event.currentTarget.dataset.width);
        resizePreview(width - (event.clientX - start));
      }}
      onPointerUp={() => savePreviewWidth()}
      onLostPointerCapture={() => savePreviewWidth()}
    />
  );
}

function BoardPreviewPane() {
  const preview = createMemo(() => {
    header.version();
    const state = boardPreview();
    if (state.kind !== 'session') return { kind: 'missing' as const };
    const session = facts.sessions.get(state.id);
    if (!session) return { kind: 'loading' as const };
    const project = projectRegistry.get(session.project_id);
    if (!project || session.archived || project.archived) return { kind: 'missing' as const };
    return { kind: 'open' as const, view: visitSession(session.id, project) };
  });
  const view = () => {
    const current = preview();
    return current.kind === 'open' ? current.view : undefined;
  };
  return (
    <section class="board-preview" aria-label="会话预览">
      <Show
        when={view()}
        fallback={
          <div class="board-missing">
            <p>{preview().kind === 'loading' ? '正在读取会话…' : '找不到该会话。'}</p>
            <Button type="button" class="secondary-button" onClick={() => actions.closePreview()}>
              返回看板
            </Button>
          </div>
        }
      >
        {(view) => (
          <SessionPane
            paneId="preview"
            target={() => (header.version(), view())}
            toolbar={
              <>
                <Button
                  type="button"
                  class="secondary-button board-back"
                  onClick={() => actions.closePreview()}
                >
                  返回看板
                </Button>
                <Button type="button" class="secondary-button" onClick={() => actions.openPreviewed()}>
                  打开会话
                </Button>
                <Button
                  type="button"
                  class="icon-button"
                  aria-label="关闭预览"
                  title="关闭预览"
                  onClick={() => actions.closePreview()}
                >
                  <Icon name="close" />
                </Button>
              </>
            }
          />
        )}
      </Show>
    </section>
  );
}

function BoardFilters() {
  const state = createMemo(() => filters());
  const choices = createMemo(() => {
    projects.version();
    return ui.projects;
  });
  return (
    <div class="board-filters">
      <label>
        <span class="sr-only">项目</span>
        <select
          aria-label="项目筛选"
          value={state().projectId ?? ''}
          onChange={(event) => actions.filterBoard({ projectId: event.currentTarget.value || null })}
        >
          <option value="">全部项目</option>
          <For each={choices()}>
            {(project) => <option value={project.id}>{projectName(project)}</option>}
          </For>
        </select>
      </label>
      <label>
        <span class="sr-only">搜索</span>
        <input
          aria-label="搜索 Agent"
          placeholder="搜索"
          value={state().query}
          onInput={(event) => actions.filterBoard({ query: event.currentTarget.value })}
        />
      </label>
      <label>
        <span class="sr-only">状态</span>
        <select
          aria-label="状态筛选"
          value={state().status}
          onChange={(event) =>
            actions.filterBoard({
              status: boardStatus(event.currentTarget.value),
            })
          }
        >
          <For each={Object.entries(boardStatuses)}>
            {([value, label]) => <option value={value}>{label}</option>}
          </For>
        </select>
      </label>
    </div>
  );
}

function AgentCard(props: { id: string }) {
  const session = createMemo(() => {
    projects.version();
    return facts.sessions.get(props.id);
  });
  const selected = () => {
    header.version();
    return previewSessionId() === props.id;
  };
  return (
    <Show when={session()}>
      {(view) => (
        <article
          class="agent-card"
          classList={{ selected: selected(), child: !!view().parent_id }}
          data-session={view().id}
        >
          <Button
            type="button"
            class="agent-card-title"
            aria-current={selected() ? 'true' : undefined}
            onClick={() => actions.previewSession(view().id)}
          >
            <span>{view().parent_id ? view().name || 'Agent' : view().title || '新会话'}</span>
            <Show when={view().parent_id}>
              <span class="agent-role">子代理</span>
            </Show>
          </Button>
          <span class="agent-card-status">{statusLine(view())}</span>
          <div class="agent-step">
            <PartStep
              part={view().current_step ?? undefined}
              streaming={!!view().active_message_id}
              directory={projectRegistry.get(view().project_id)?.directory}
            />
          </div>
          <span class="agent-meta">
            <Show when={view().model}>
              <span>{view().model}</span>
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
