import { Link } from '@kobalte/core/link';
import { closeContextMenu } from './components/context-menu';
import { createMemo, createEffect, on, Show, onMount, onCleanup } from 'solid-js';
import { initialize } from './controller';
import { Sidebar } from './components/sidebar';
import { Conversation } from './components/conversation';
import { ConversationHeader, Composer } from './components/composer';
import { WorkspacePanel } from './components/workspace-panel';
import { ResizeHandle } from './components/resize-handle';
import { collapsed, widths, constrainWidths } from './layout';
import { header, ui } from './store';
import { Icon } from './components/icon';
import { ProjectDialog, RenameSessionDialog } from './components/dialogs';
import { SettingsDialog } from './components/settings-dialog';
import { CommandPalette } from './components/command-palette';
import { Notice, ToastRegion } from './components/feedback';
import { Button } from '@kobalte/core/button';
import { actions } from './actions';
import { TerminalDock } from './components/terminal-dock';
import { terminalTabs, resetTerminals } from './terminal-state';
import { installWorkspaceShortcuts } from './workspace-shortcuts';

export function App() {
  const hasConversation = createMemo(() => {
    header.version();
    return !!(ui.session || ui.draft);
  });
  const directory = createMemo(() => {
    header.version();
    return ui.project?.directory;
  });
  createEffect(on(directory, resetTerminals, { defer: true }));
  onMount(() => {
    const dispose = initialize();
    const disposeShortcuts = installWorkspaceShortcuts(() => !!directory());
    const closeMenu = () => closeContextMenu();
    window.addEventListener('resize', closeMenu);
    constrainWidths();
    window.addEventListener('resize', constrainWidths);
    onCleanup(() => {
      dispose();
      disposeShortcuts();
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
            'without-project': !directory(),
          }}
          style={{ '--left-width': `${widths().left}px`, '--right-width': `${widths().right}px` }}
        >
          <Sidebar />
          <main id="main-content" class="center-workspace" tabIndex="-1">
            <div class="conversation-pane">
              <ConversationHeader />
              <Notice />
              <div class="transcript-frame">
                <Conversation />
                <Button
                  onClick={() => actions.returnToBottom()}
                  id="scroll-bottom"
                  class="scroll-bottom hidden"
                  type="button"
                  aria-label="回到底部"
                >
                  <Icon name="down" />
                </Button>
              </div>
              <Composer />
            </div>
            <Show when={directory()} keyed>
              {(dir) => (
                <Show when={terminalTabs().length > 0}>
                  <TerminalDock directory={dir} />
                </Show>
              )}
            </Show>
          </main>
          <WorkspacePanel />
          <ResizeHandle side="left" />
          <ResizeHandle side="right" />
        </div>
      </div>
      <ProjectDialog />
      <RenameSessionDialog />
      <SettingsDialog />
      <CommandPalette />
      <ToastRegion />
    </>
  );
}
