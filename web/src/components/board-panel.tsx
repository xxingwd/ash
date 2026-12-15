import { Tabs } from '@kobalte/core/tabs';
import { createEffect, on, Show } from 'solid-js';
import type { SessionWorkspace } from '../session-workspace';
import { revealRight } from '../layout';
import { boardPath } from '../navigation';
import { WorkspaceContext } from '../workspace-context';
import { WorkspaceTabs, WorkspaceContents } from './workspace-panel';
import { WorkspaceHeaderMenu } from './workspace-menu';
import { ObservedAgentOverview } from './observed-agent-overview';
import { Icon } from './icon';
import { PanelSidebar } from './panel-sidebar';
import { PanelTab } from './panel-tab';
import { SessionPane } from './session-pane';

export function BoardPanel(props: { workspace: SessionWorkspace }) {
  const source = props.workspace;
  const workspace = source.panel;
  const target = () => {
    const route = source.route();
    return route.kind === 'board'
      ? route.previewId
      : route.kind === 'board-project'
        ? route.projectId
        : undefined;
  };
  createEffect(
    on([target, workspace], ([id, panel], previous) => {
      if (id && id !== previous?.[0]) revealRight();
      panel.select('conversation');
    }),
  );
  return (
    <WorkspaceHeaderMenu workspace={workspace()} value={workspace().active()}>
      {(MenuHeader) => (
        <PanelSidebar
          label="看板侧栏"
          value={workspace().active()}
          onChange={(id) => workspace().select(id)}
          heading={MenuHeader}
          tabs={
            <>
              <PanelTab
                value="conversation"
                title="会话"
                icon={<Icon name="message" />}
                selected={workspace().active() === 'conversation'}
              />
              <Show when={!!target() && workspace()} keyed>
                {(panel) => <WorkspaceTabs workspace={panel} />}
              </Show>
            </>
          }
        >
          <Tabs.Content
            class="workspace-tab-content board-preview"
            value="conversation"
            forceMount
            hidden={workspace().active() !== 'conversation'}
          >
            <Show
              when={target()}
              fallback={
                <div class="board-missing">
                  <Icon name="message" />
                  <p>选择 Agent 查看会话</p>
                </div>
              }
            >
              <WorkspaceContext.Provider value={workspace}>
                <SessionPane paneId="preview" workspace={source} />
              </WorkspaceContext.Provider>
            </Show>
          </Tabs.Content>
          <Show when={!!target() && workspace()} keyed>
            {(panel) => (
              <WorkspaceContents
                workspace={panel}
                agentSource={source}
                selectAgent={(id) => source.open(boardPath(id))}
                renderInfo={() => (
                  <ObservedAgentOverview
                    session={source.session}
                    sessionId={source.sessionId}
                    tree={source.tree}
                    tasks={source.tasks}
                    resume={source.resumeQueue}
                    refresh={source.connect}
                    refreshing={source.connecting}
                    select={(id) => source.open(boardPath(id))}
                    pin={(id, name) => panel.open({ kind: 'agent', sessionId: id, name })}
                  />
                )}
              />
            )}
          </Show>
        </PanelSidebar>
      )}
    </WorkspaceHeaderMenu>
  );
}
