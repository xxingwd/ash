import { ScrollArea } from './scroll-area';
import { Collapsible } from '@kobalte/core/collapsible';
import { Drawer } from './drawer';
import { RowMenu, closeContextMenu } from './context-menu';
import { closeDrawer, openProjectDialog, openSettings, openCommandPalette } from '../overlays';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { createEffect, createMemo, createSignal, For, on, Show } from 'solid-js';
import {
  facts,
  header,
  isRunning,
  openedSession,
  openedSessionId,
  phaseLabel,
  projectName,
  projects,
  sessionsFor,
  ui,
  unread,
} from '../store';
import type { Project, Session } from '../protocol';
import { Icon, Spinner } from './icon';
import { Brand } from './brand';
import styles from './sidebar.module.css';
import { toggleSide } from '../layout';
import { shortcutLabel } from '../shortcuts';
import { PanelLeftClose } from 'lucide-solid';

function SessionStatus(props: { view: Session | undefined; unread: boolean }) {
  const busy = () => isRunning(props.view);
  const label = () => (busy() ? phaseLabel(props.view) : '执行结束，有未读消息');
  return (
    <Show when={busy() || props.unread}>
      <span
        class={`session-state ${busy() ? 'loading' : 'unread'}`}
        role="img"
        aria-label={label()}
        title={label()}
      >
        <Show when={busy()} fallback={<span class="unread-dot" />}>
          <Spinner />
        </Show>
      </span>
    </Show>
  );
}
export function Sidebar() {
  const directories = createMemo(() => {
    projects.version();
    return ui.projects.map((project) => project.directory);
  });
  return (
    <Drawer name="projects" class={`left-rail ${styles.root}`} label="项目与会话导航">
      <header class="sidebar-header">
        <Brand />
        <div class="sidebar-actions">
          <Button
            class="icon-button desktop-left-toggle"
            aria-label="折叠项目侧栏"
            onClick={() => toggleSide('left')}
          >
            <PanelLeftClose />
          </Button>
          <Button
            class="icon-button drawer-close"
            type="button"
            data-close-drawer
            onClick={() => closeDrawer()}
            aria-label="关闭项目侧栏"
          >
            <Icon name="close" />
          </Button>
        </div>
      </header>
      <div class="mode-switch" role="tablist" aria-label="导航模式">
        <Button
          type="button"
          role="tab"
          class="mode-tab"
          aria-selected={(() => {
            header.version();
            return ui.surface.kind !== 'board';
          })()}
          onClick={() => actions.showSessions()}
        >
          会话
        </Button>
        <Button
          type="button"
          role="tab"
          class="mode-tab"
          aria-selected={(() => {
            header.version();
            return ui.surface.kind === 'board';
          })()}
          onClick={() => actions.showBoard()}
        >
          Agent 看板
        </Button>
      </div>
      <Button
        onClick={openCommandPalette}
        id="show-commands"
        class="sidebar-search"
        type="button"
        title="搜索会话与命令"
      >
        <Icon name="search" />
        <span>搜索</span>
        <span class="shortcut-hint">{shortcutLabel('commandPalette')}</span>
      </Button>
      <div class="rail-heading">
        <span>项目</span>
        <Button
          onClick={openProjectDialog}
          id="add-project"
          class="icon-button sidebar-add"
          type="button"
          aria-label="添加项目"
          title="添加项目"
        >
          <Icon name="plus" />
        </Button>
      </div>
      <ScrollArea
        role="navigation"
        onScroll={() => closeContextMenu(false)}
        id="project-list"
        aria-label="项目列表"
      >
        <For
          each={directories()}
          fallback={
            <p class="empty-copy">
              还没有打开的项目。
              <br />
              点击 + 添加一个项目目录。
            </p>
          }
        >
          {(directory) => <ProjectGroup directory={directory} />}
        </For>
      </ScrollArea>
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
function ProjectGroup(props: { directory: string }) {
  const project = createMemo(() => {
    projects.version();
    return ui.projects.find((project) => project.directory === props.directory)!;
  });
  const name = () => projectName(project());
  const expanded = createMemo(() => {
    projects.version();
    return !ui.collapsedProjects.has(props.directory);
  });
  const sessions = createMemo(() => {
    projects.version();
    return sessionsFor(project());
  });
  const visible = createMemo(() => {
    projects.version();
    const all = sessions(),
      rows = all.slice(0, ui.sessionLimits.get(props.directory) ?? 8);
    const selected = all.find((row) => row.id === (openedSession()?.root_id ?? openedSessionId()));
    if (selected && !rows.includes(selected)) rows.push(selected);
    return rows.map((row) => row.id);
  });
  const listId = () => `project-sessions-${encodeURIComponent(props.directory)}`;
  return (
    <Collapsible
      as="section"
      class="project-group"
      data-project-directory={props.directory}
      open={expanded()}
      onOpenChange={(value) => actions.setProjectCollapsed(props.directory, !value)}
      forceMount
    >
      <RowMenu project={project()}>
        <div class="project-heading" data-project-menu={props.directory}>
          <Collapsible.Trigger
            onKeyDown={(event) => {
              if (['ArrowLeft', 'ArrowRight'].includes(event.key)) {
                event.preventDefault();
                actions.setProjectCollapsed(props.directory, event.key === 'ArrowLeft');
              }
            }}
            class="project-label"
            type="button"
            data-project-label={props.directory}
            aria-label={`${expanded() ? '折叠' : '展开'} ${name()}`}
            title={props.directory}
            onClick={() => {
              if (ui.surface.kind === 'board') actions.filterBoard({ projectId: project().id });
            }}
          >
            <Icon name="folder" />
            <span class="project-name">{name()}</span>
          </Collapsible.Trigger>
          <Button
            class="icon-button sidebar-add new-session"
            type="button"
            data-new={props.directory}
            onClick={() => actions.newDraft(project())}
            aria-label={`在 ${name()} 中新建会话`}
            title="新建会话"
          >
            <Icon name="plus" />
          </Button>
        </div>
      </RowMenu>
      <Collapsible.Content class="session-list" id={listId()} hidden={!expanded()}>
        <For each={visible()}>{(id) => <SessionNode project={project()} id={id} />}</For>
        <Show when={sessions().length > visible().length}>
          <Button
            class="more-sessions"
            type="button"
            data-more={props.directory}
            onClick={() => {
              ui.sessionLimits.set(props.directory, (ui.sessionLimits.get(props.directory) ?? 8) + 20);
              projects.publish();
            }}
          >
            更多会话
          </Button>
        </Show>
      </Collapsible.Content>
    </Collapsible>
  );
}

function SessionNode(props: { project: Project; id: string }) {
  const view = createMemo(() => {
    projects.version();
    return facts.sessions.get(props.id);
  });
  const children = createMemo(() => {
    projects.version();
    return [...facts.sessions.values()]
      .filter(
        (session) =>
          session.project_id === props.project.id && session.parent_id === props.id && !session.archived,
      )
      .map((session) => session.id);
  });
  const selected = () => {
    projects.version();
    return openedSessionId() === props.id;
  };
  const hasUnread = () => {
    projects.version();
    return unread.has(props.id);
  };
  const label = () => (view()?.parent_id ? view()?.name || 'Agent' : view()?.title || '新会话');
  const [expanded, setExpanded] = createSignal(false);
  const containsSelection = createMemo(() => {
    projects.version();
    let current = openedSession();
    while (current?.parent_id) {
      if (current.parent_id === props.id) return true;
      current = facts.sessions.get(current.parent_id) ?? null;
    }
    return false;
  });
  // Reveal the selected Agent's ancestors, while allowing deliberate manual collapse.
  createEffect(
    on(containsSelection, (value) => {
      if (value) setExpanded(true);
    }),
  );
  const listId = () => `session-agents-${props.id}`;
  return (
    <div class="session-node">
      <RowMenu project={props.project} session={props.id}>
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
            title={view()?.title || label()}
          >
            <span class="session-title">{label()}</span>
            <SessionStatus view={view()} unread={hasUnread()} />
          </Button>
          <Show when={children().length}>
            <Button
              class="icon-button agent-expand"
              type="button"
              aria-expanded={expanded()}
              aria-controls={listId()}
              aria-label={`${expanded() ? '收起' : '展开'} ${label()} 的子 Agent`}
              title={`${expanded() ? '收起' : '展开'}子 Agent（${children().length}）`}
              onClick={() => setExpanded((value) => !value)}
            >
              <Icon name="chevron" />
            </Button>
          </Show>
        </div>
      </RowMenu>
      <div
        id={listId()}
        class="agent-list"
        role="group"
        aria-label={`${label()} 的子 Agent`}
        hidden={!expanded()}
      >
        <Show when={expanded()}>
          <For each={children()}>{(id) => <SessionNode project={props.project} id={id} />}</For>
        </Show>
      </div>
    </div>
  );
}
