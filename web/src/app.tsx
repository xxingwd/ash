import { Link } from '@kobalte/core/link';
import { useLocation, useNavigate } from '@solidjs/router';
import { closeContextMenu } from './components/context-menu';
import { createMemo, createEffect, on, Show, onMount, onCleanup } from 'solid-js';
import { initialize } from './controller';
import { Sidebar } from './components/sidebar';
import { SessionLayout } from './components/session-layout';
import { BotsPage } from './components/bots';
import { BoardLayout } from './components/agent-board';
import { ResizeHandle } from './components/resize-handle';
import { collapsed, widths, constrainWidths } from './layout';
import { header, openedProject, projectRegistry, ui } from './store';
import { DeleteSessionDialog, ProjectDialog, RenameSessionDialog } from './components/dialogs';
import { SettingsDialog } from './components/settings-dialog';
import { CommandPalette } from './components/command-palette';
import { ToastRegion } from './components/feedback';
import { bindTerminalProject, restoreTerminals } from './terminal-state';
import { installWorkspaceShortcuts } from './workspace-shortcuts';
import { BandwidthMeter } from './components/bandwidth-meter';
import { actions } from './actions';
import { setNotice } from './overlays';

export function App() {
  const location = useLocation();
  const routerNavigate = useNavigate();
  const hasConversation = createMemo(() => {
    header.version();
    return !!ui.opened;
  });
  const board = createMemo(() => {
    header.version();
    return ui.surface.kind === 'board';
  });
  const bots = createMemo(() => {
    header.version();
    return ui.surface.kind === 'bots';
  });
  const directory = createMemo(() => {
    header.version();
    return openedProject()?.directory;
  });
  createEffect(() => {
    header.version();
    bindTerminalProject(openedProject()?.id);
  });
  onMount(() => {
    const controller = initialize({
      path: () => location.pathname,
      navigate: (path, replace) => routerNavigate(path, { replace, scroll: false }),
    });
    createEffect(on(() => location.pathname, controller.routeChanged));
    const disposeShortcuts = installWorkspaceShortcuts(() => !board() && !!directory());
    const closeMenu = () => closeContextMenu();
    const refresh = () => restoreTerminals();
    window.addEventListener('focus', refresh);
    window.addEventListener('resize', closeMenu);
    constrainWidths();
    window.addEventListener('resize', constrainWidths);
    onCleanup(() => {
      controller.dispose();
      disposeShortcuts();
      window.removeEventListener('focus', refresh);
      window.removeEventListener('resize', closeMenu);
      window.removeEventListener('resize', constrainWidths);
    });
  });
  return (
    <>
      <Link class="skip-link" href="#main-content">
        跳到主内容
      </Link>
      <div class="app-shell" classList={{ 'has-conversation': hasConversation() }} aria-busy="true">
        <div
          class="workspace-grid"
          classList={{
            'left-collapsed': collapsed().left,
            'right-collapsed': collapsed().right,
            'without-project': !board() && (!directory() || bots()),
            'board-workspace': board(),
          }}
          style={{ '--left-width': `${widths().left}px`, '--right-width': `${widths().right}px` }}
        >
          <Sidebar />
          <Show
            when={bots()}
            fallback={
              <Show when={board()} fallback={<SessionLayout />}>
                <BoardLayout />
              </Show>
            }
          >
            <BotsPage
              onOpen={(bot) => {
                const project = projectRegistry.get(bot.project_id);
                if (project) actions.navigate(project, bot.id);
                else setNotice('找不到 Bot 所属项目。');
              }}
            />
          </Show>
          <ResizeHandle side="left" />
          <ResizeHandle side="right" />
        </div>
      </div>
      <BandwidthMeter />
      <ProjectDialog />
      <RenameSessionDialog />
      <SettingsDialog />
      <DeleteSessionDialog />
      <CommandPalette />
      <ToastRegion />
    </>
  );
}
