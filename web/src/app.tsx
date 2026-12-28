import { sessionLabel } from './store';
import { Link } from '@kobalte/core/link';
import { useLocation, useNavigate } from '@solidjs/router';
import { createEffect, createMemo, createSignal, on, onMount, onCleanup, Show } from 'solid-js';
import { closeContextMenu } from './components/context-menu';
import { createSessionActions } from './components/session-actions';
import { createProjectMenu } from './components/project-menu';
import { Sidebar } from './components/sidebar';
import { SessionLayout } from './components/session-layout';
import { BoardLayout } from './components/agent-board';
import { WorkspaceShell } from './components/workspace-shell';
import { WorktreeCleanup } from './components/worktree-cleanup';
import { ProjectDialog } from './components/dialogs';
import { SettingsDialog } from './components/settings-dialog';
import { CommandPalette, type Command } from './components/command-palette';
import { ToastRegion } from './components/feedback';
import { createBotManagement, BotMenu, BotDialogs, BotInformation } from './components/bot-management';
import { connectWorkspace } from './session-workspace';
import { installWorkspaceShortcuts } from './workspace-shortcuts';
import { bindTerminalProject, newTerminal, restoreTerminals, toggleTerminal } from './terminal-state';
import { shortcutLabel } from './shortcuts';
import { boardPath, boardProjectPath, botsPath, projectPath, sessionPath } from './navigation';
import { commandPaletteOpen, openProjectDialog, openSettings } from './overlays';
import { toggleSide } from './layout';
import { DEFAULT_SESSION_LIMIT } from './sidebar-state';
import type { Project } from './protocol';

export function App() {
  const location = useLocation();
  const navigate = useNavigate();
  const workspace = connectWorkspace(
    () => location.pathname,
    (path, replace) => navigate(path, { scroll: false, replace }),
  );
  const botManagement = createBotManagement({
    connection: () => workspace.rpc.identity(),
    instance: () => workspace.rpc.instanceId,
    botVersion: workspace.botVersion,
    facts: workspace.botFacts,
    scheduleVersion: workspace.scheduleVersion,
    detail: () => (workspace.detailReady() ? workspace.detail() : undefined),
    projects: workspace.projects,
    models: workspace.models,
    onCreated: (id) => workspace.open(sessionPath(id)),
    onDeleted: (id) => {
      if (workspace.session()?.root_id === id) navigate(botsPath(), { replace: true });
    },
  });
  workspace.setBotProjectLookup((id) => botManagement.find(id)?.workspace);
  const selectedId = createMemo(() => {
    const id = workspace.sessionId();
    return id && (workspace.session()?.root_id ?? workspace.lookup(id)?.root_id ?? id);
  });
  const botMode = () => workspace.route().kind === 'bots' || !!botManagement.find(selectedId());
  const terminalProject = createMemo(() =>
    !workspace.board() && !botMode() ? workspace.project()?.id : undefined,
  );
  createEffect(
    on([terminalProject, () => workspace.rpc.identity()], ([project, connection]) => {
      bindTerminalProject(project, project ? workspace.rpc : undefined, () => {
        const session = workspace.session();
        return session?.worktree ? session.id : undefined;
      });
      if (project && connection !== undefined) restoreTerminals();
    }),
  );
  onCleanup(() => bindTerminalProject(undefined));
  const mode = () => (workspace.board() ? 'board' : botMode() ? 'bots' : 'session');
  const openProject = (project: Pick<Project, 'id'>) =>
    workspace.open(workspace.board() ? boardProjectPath(project.id) : projectPath(project.id));
  const openSession = (id: string) => workspace.open(workspace.board() ? boardPath(id) : sessionPath(id));
  const sessionActions = createSessionActions(workspace, () => location.pathname);
  const [cleanup, setCleanup] = createSignal<{ project: Project; focus: HTMLElement | null }>();
  const projectMenu = createProjectMenu(workspace, (project, focus) => setCleanup({ project, focus }));
  const unread = workspace.unread;
  const directory = {
    projects: workspace.projects,
    catalog: workspace.directory,
    lookup: workspace.lookup,
    ready: workspace.ready,
    selected: () => ({ id: workspace.sessionId(), rootId: selectedId() }),
    openProject,
    openSession,
    sessionMenu: sessionActions.menu,
    projectMenu,
    unread,
    reorderProject: workspace.reorderProject,
    orderBusy: workspace.orderBusy,
  };
  const commands = createMemo(() => {
    if (!commandPaletteOpen()) return [];
    const project = workspace.project();
    return [
      {
        id: 'new-session',
        label: '新建会话',
        detail: '在当前项目中开始新的会话',
        disabled: !project,
        run: () => {
          if (project) openProject(project);
        },
      },
      { id: 'open-project', label: '打开项目', detail: '添加项目目录', run: openProjectDialog },
      { id: 'settings', label: '全局设置', detail: '设置与偏好', run: () => openSettings() },
      { id: 'models', label: '管理模型与供应商', detail: '配置模型', run: () => openSettings('models') },
      {
        id: 'extensions',
        label: '管理扩展',
        detail: 'MCP 服务与技能',
        run: () => openSettings('extensions'),
      },
      {
        id: 'appearance',
        label: '外观设置',
        detail: '亮色、暗色与跟随系统',
        run: () => openSettings('appearance'),
      },
      { id: 'shortcuts', label: '键盘快捷键', detail: '查看快捷键', run: () => openSettings('shortcuts') },
      {
        id: 'archived',
        label: '归档会话',
        detail: '查看和恢复归档会话',
        run: () => openSettings('archived'),
      },
      { id: 'bots', label: '管理 Bot', detail: 'Bot 配置与定时任务', run: () => workspace.open(botsPath()) },
      {
        id: 'refresh',
        label: '刷新状态',
        detail: '重新连接并同步项目与会话',
        run: () => void workspace.connect(),
      },
      {
        id: 'left-sidebar',
        label: '显示 / 隐藏项目侧栏',
        detail: '调整工作区布局',
        run: () => toggleSide('left'),
      },
      {
        id: 'right-sidebar',
        label: '显示 / 隐藏工作区侧栏',
        detail: '查看会话信息',
        disabled: !workspace.board() && !workspace.sidePanel(),
        run: () => toggleSide('right'),
      },
      ...(terminalProject()
        ? [
            {
              id: 'terminal',
              label: '显示 / 隐藏终端',
              detail: '底部终端面板',
              keys: shortcutLabel('toggleTerminal'),
              run: toggleTerminal,
            },
            {
              id: 'new-terminal',
              label: '新建终端',
              detail: '新的终端标签页',
              keys: shortcutLabel('newTerminal'),
              run: newTerminal,
            },
          ]
        : []),
      ...workspace.commands(),
      ...sessionActions.commands(),
    ] satisfies Command[];
  });
  function sessionCommands(search: boolean): Command[] {
    if (!commandPaletteOpen()) return [];
    const names = new Map(
      workspace
        .projects()
        .filter((row) => !row.archived)
        .map((row) => [row.id, row.name || row.directory]),
    );
    const rows = search
      ? workspace.sessionLabels().filter((row) => !row.archived && names.has(row.project_id))
      : workspace
          .directory()
          .roots.filter((row) => names.has(row.project_id))
          .slice(0, DEFAULT_SESSION_LIMIT)
          .map(({ id }) => workspace.lookup(id)!);
    return rows.map((row) => ({
      id: `session:${row.id}`,
      label: sessionLabel(row),
      detail: row.worktree
        ? `工作树 · ${row.worktree.branch} · ${names.get(row.project_id)}`
        : `切换会话 · ${names.get(row.project_id)}`,
      keywords: row.worktree?.directory,
      run: () => openSession(row.id),
    }));
  }
  onMount(() => {
    const disposeShortcuts = installWorkspaceShortcuts(
      () => !!terminalProject(),
      () => workspace.board() || workspace.sidePanel(),
    );
    const closeMenu = () => closeContextMenu();
    window.addEventListener('resize', closeMenu);
    onCleanup(() => {
      disposeShortcuts();
      window.removeEventListener('resize', closeMenu);
    });
  });
  return (
    <>
      <Link class="skip-link" href="#main-content">
        跳到主内容
      </Link>
      <WorkspaceShell
        conversation={!!workspace.owner()}
        rightPanel={workspace.board() || workspace.sidePanel()}
        board={workspace.board()}
      >
        <Sidebar
          directory={directory}
          mode={mode()}
          openMode={workspace.openMode}
          botMenu={
            <BotMenu
              manager={botManagement}
              selectedId={selectedId()}
              onOpenSession={openSession}
              unread={unread}
            />
          }
        />
        <Show
          when={workspace.board()}
          fallback={
            <SessionLayout
              workspace={workspace}
              bots={botMode()}
              botInfo={(id) =>
                botManagement.find(id) ? <BotInformation manager={botManagement} botId={id} /> : undefined
              }
            />
          }
        >
          <BoardLayout
            workspace={workspace}
            sessionMenu={sessionActions.menu}
            projectMenu={projectMenu}
            unread={unread}
          />
        </Show>
      </WorkspaceShell>
      <ProjectDialog
        add={async (input, signal) => {
          const project = await workspace.rpc.call<Project>('project/create', input);
          signal.throwIfAborted();
          openProject(project);
        }}
      />
      <Show when={cleanup()} keyed>
        {(target) => (
          <WorktreeCleanup
            project={target.project}
            focus={target.focus}
            rpc={workspace.rpc}
            close={() => setCleanup(undefined)}
          />
        )}
      </Show>
      {sessionActions.dialog()}
      <BotDialogs manager={botManagement} />
      <SettingsDialog
        rpc={workspace.rpc}
        archiveVersion={workspace.archiveVersion()}
        projects={workspace.projects()}
        refreshModels={workspace.refreshModels}
        directory={workspace.project()?.directory}
      />
      <CommandPalette commands={commands} sessions={sessionCommands} />
      <ToastRegion />
    </>
  );
}
