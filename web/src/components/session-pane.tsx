import { sessionLabel } from '../store';
import { Show } from 'solid-js';
import type { PaneId } from '../pane-state';
import { paneDomId } from '../pane-state';
import type { SessionWorkspace } from '../session-workspace';
import { Button } from '@kobalte/core/button';
import { ConversationHeaderFrame } from './conversation-header';
import { Conversation } from './conversation';
import { Notice } from './feedback';
import { WorkspaceWelcome } from './workspace-welcome';
import { openCommandPalette, openProjectDialog } from '../overlays';

export function SessionPane(props: { paneId: PaneId; workspace: SessionWorkspace; bots?: boolean }) {
  const workspace = props.workspace;
  const title = () => {
    const session = workspace.session();
    if (session) return sessionLabel(session);
    return workspace.project() ? '新会话' : '工作区';
  };
  const projectLabel = () => {
    const project = workspace.project();
    if (!project) return;
    return project.name || project.directory;
  };
  const domId = (name: string) => paneDomId(props.paneId, name);
  return (
    <div
      class="conversation-pane"
      data-pane={props.paneId}
      data-shortcut-scope="conversation"
      data-session={workspace.sessionId()}
      data-ready={!!workspace.detail()}
    >
      <ConversationHeaderFrame
        shell={props.paneId === 'primary'}
        sidePanel={workspace.sidePanel()}
        project={projectLabel()}
        directory={workspace.project()?.directory}
        worktree={workspace.session()?.worktree}
        verifyWorktree={() =>
          workspace.rpc.call<null>('worktree/verify', { session_id: workspace.sessionId() })
        }
        title={title()}
        projectId={domId('session-project')}
        titleId={domId('session-title')}
      />
      <Notice />
      <Show when={workspace.alert()}>
        {(message) => (
          <div class="notice" role="alert">
            {message()}
            <Button
              class="text-button"
              disabled={workspace.connecting()}
              onClick={() => void workspace.connect()}
            >
              重新连接
            </Button>
          </div>
        )}
      </Show>
      <Show
        when={workspace.owner()}
        keyed
        fallback={
          <Show
            when={
              (workspace.route().kind === 'home' || workspace.route().kind === 'bots') && workspace.ready()
            }
            fallback={
              <p class="welcome" role="status">
                {workspace.missing()}
              </p>
            }
          >
            <WorkspaceWelcome bots={props.bots} openProject={openProjectDialog} search={openCommandPalette} />
          </Show>
        }
      >
        {(key) => {
          const pane = workspace.bindPane(key);
          return (
            <>
              <Conversation
                paneId={props.paneId}
                bot={props.bots}
                rpc={workspace.rpc}
                binding={pane.binding}
                models={workspace.models}
                project={workspace.project}
                session={workspace.session}
                draft={pane.draft}
                onStart={pane.openSession}
                registerCommands={workspace.registerCommands}
              />
            </>
          );
        }}
      </Show>
    </div>
  );
}
