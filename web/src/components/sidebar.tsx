import { preserveListMoves } from '../list-moves';
import { ScrollArea } from './scroll-area';
import { Collapsible } from '@kobalte/core/collapsible';
import { Drawer } from './drawer';
import { RowMenu, closeContextMenu } from './context-menu';
import { closeDrawer, openProjectDialog, openSettings, openCommandPalette } from '../overlays';
import { Button } from '@kobalte/core/button';
import { Link } from '@kobalte/core/link';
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
  projectRegistry,
  projects,
  sessionsFor,
  ui,
  unread,
  recentSessions,
  visibleSessionIds,
  previewSessionId,
} from '../store';
import { sessionOrder } from '../session-order';
import type { Project, Session } from '../protocol';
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

function SessionStatus(props: { view: Session | undefined; unread: boolean }) {
  const busy = () => isRunning(props.view);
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
  const [rangeVersion, setRangeVersion] = createSignal(0);
  const directories = createMemo(() => {
    projects.version();
    return ui.projects.map((project) => project.directory);
  });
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
            return ui.surface.kind !== 'board' ? 'page' : undefined;
          })()}
          onClick={(event) => {
            if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
            event.preventDefault();
            actions.showSessions();
          }}
        >
          会话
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
          Agent 看板
        </Link>
      </nav>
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
      <ScrollArea
        role="navigation"
        onScroll={() => closeContextMenu(false)}
        ref={preserveListMoves}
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
          <div data-sidebar-projects ref={preserveListMoves}>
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
              {(directory) => <ProjectGroup directory={directory} rangeVersion={rangeVersion()} />}
            </For>
          </div>
        </SessionGroup>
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
function RecentSessions() {
  const range = createSessionLimit();
  const sessions = createMemo(() => {
    projects.version();
    return recentSessions();
  });
  const project = (id: string) => {
    projects.version();
    return projectRegistry.get(facts.sessions.get(id)!.project_id)!;
  };
  const visible = createMemo(() => {
    projects.version();
    header.version();
    const selected =
      ui.surface.kind === 'board' ? facts.sessions.get(previewSessionId() ?? '') : openedSession();
    return visibleSessionIds(
      sessions().map((s) => s.id),
      range.limit(),
      selected?.root_id ?? null,
    );
  });
  return (
    <Show when={sessions().length}>
      <SessionGroup preference="ash.sidebar.recent.collapsed" title="最近" onCollapse={range.reset}>
        <div ref={preserveListMoves} class="session-list recent-sessions">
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

function ProjectGroup(props: { directory: string; rangeVersion: number }) {
  const project = createMemo(() => {
    projects.version();
    return [...projectRegistry.values()].find((project) => project.directory === props.directory)!;
  });
  const name = () => projectName(project());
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
    );
  });
  const listId = () => `project-sessions-${encodeURIComponent(props.directory)}`;
  return (
    <Collapsible
      as="section"
      class="project-group"
      data-project-directory={props.directory}
      open={expanded()}
      onOpenChange={changeExpanded}
      forceMount
    >
      <RowMenu project={project()}>
        <div class="project-heading" data-project-menu={props.directory}>
          <Collapsible.Trigger
            ref={projectTrigger}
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
        <For each={visible()}>{(id) => <SessionNode project={project()} id={id} />}</For>
        <Show when={sessions().length > visible().length}>
          <Button class="more-sessions" type="button" data-more={props.directory} onClick={range.more}>
            更多会话
          </Button>
        </Show>
      </Collapsible.Content>
    </Collapsible>
  );
}

function SessionNode(props: { project: Project; id: string; instance?: string }) {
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
  // Reveal the selected Agent's ancestors, while allowing deliberate manual collapse.
  createEffect(
    on(selectionInTree, (value) => {
      if (value) setExpanded(true);
    }),
  );
  const listId = () => `session-agents-${props.instance ? `${props.instance}-` : ''}${props.id}`;
  return (
    <Collapsible class="session-node" open={expanded()} onOpenChange={changeExpanded} forceMount>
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
