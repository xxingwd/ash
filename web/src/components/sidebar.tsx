import { ScrollArea } from './scroll-area';
import { Collapsible } from '@kobalte/core/collapsible';
import { Drawer } from './drawer';
import { RowMenu, closeContextMenu } from './context-menu';
import { closeDrawer, openProjectDialog, openSettings, openCommandPalette } from '../overlays';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { createMemo, For, Show } from 'solid-js';
import { ui, projects, cachedViews, projectName, sessionsFor, phaseLabel, unread, isRunning } from '../store';
import type { SessionView } from '../types';
import { Icon, Spinner } from './icon';
import styles from './sidebar.module.css';
import { toggleSide } from '../layout';
import { primaryKey } from '../workspace-shortcuts';
import { PanelLeftClose } from 'lucide-solid';

function SessionStatus(props: { view: SessionView | undefined; unread: boolean }) {
  const busy = () => isRunning(props.view);
  const label = () => (busy() ? phaseLabel(props.view?.phase) : '执行结束，有未读消息');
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
  const busy = createMemo(() => {
    projects.version();
    return ui.navigationBusy;
  });
  return (
    <Drawer name="projects" class={`left-rail ${styles.root}`} label="项目与会话导航">
      <header class="sidebar-header">
        <div class="brand-word">
          ash<span>.</span>
        </div>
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
      <div class="rail-heading">
        <span>项目</span>
        <Button
          onClick={openProjectDialog}
          id="add-project"
          class="icon-button"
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
        aria-busy={busy()}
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
        <Button onClick={openCommandPalette} id="show-commands" class="rail-link" type="button">
          <Icon name="search" />
          命令面板<span class="shortcut-hint">{primaryKey} K</span>
        </Button>
        <Button onClick={() => openSettings()} id="show-settings" class="rail-link" type="button">
          <Icon name="settings" />
          全局设置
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
    const selected = all.find((row) => row.id === ui.session);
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
          >
            <span class="project-name">{name()}</span>
          </Collapsible.Trigger>
          <Button
            class="icon-button new-session"
            type="button"
            data-new={props.directory}
            onClick={() => actions.newDraft(project())}
            disabled={!!project().error}
            aria-label={`在 ${name()} 中新建会话`}
            title="新建会话"
          >
            <Icon name="plus" />
          </Button>
        </div>
      </RowMenu>
      <Collapsible.Content class="session-list" id={listId()} hidden={!expanded()}>
        <Show when={project().error}>
          <p class="project-error">{project().error}</p>
        </Show>
        <For each={visible()}>
          {(id) => {
            const row = createMemo(() => {
              projects.version();
              return sessions().find((row) => row.id === id);
            });
            const view = createMemo(() => {
              projects.version();
              return id === ui.session ? (ui.view ?? undefined) : cachedViews.get(id);
            });
            const selected = createMemo(() => {
              projects.version();
              return id === ui.session;
            });
            const hasUnread = () => {
              projects.version();
              return unread.has(id);
            };
            return (
              <RowMenu project={project()} session={id}>
                <Button
                  onClick={() => actions.navigate(project(), id)}
                  class="session-row"
                  classList={{ selected: selected() }}
                  type="button"
                  data-session={id}
                  data-project={props.directory}
                  aria-haspopup="menu"
                  aria-current={selected() ? 'true' : undefined}
                  title={view()?.title || row()?.title || '新会话'}
                >
                  <span class="session-title">{view()?.title || row()?.title || '新会话'}</span>
                  <SessionStatus view={view()} unread={hasUnread()} />
                </Button>
              </RowMenu>
            );
          }}
        </For>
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
