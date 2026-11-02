import { Tabs } from '@kobalte/core/tabs';
import { createEffect, createMemo, on, Show } from 'solid-js';
import { actions } from '../actions';
import { revealRight } from '../layout';
import { boardPreview, facts, header, projectRegistry } from '../store';
import { findSessionView } from '../session-view';
import { WorkspaceContext } from '../workspace-context';
import { WorkspaceTabs, WorkspaceContents } from './workspace-panel';
import { WorkspaceHeaderMenu } from './workspace-menu';
import { Icon } from './icon';
import { PanelSidebar } from './panel-sidebar';
import { PanelTab } from './panel-tab';
import { SessionPane } from './session-pane';

export function BoardPanel() {
  const preview = createMemo(() => {
    header.version();
    const state = boardPreview();
    if (state.kind === 'closed') return { kind: 'closed' as const };
    if (state.kind === 'missing') return { kind: 'missing' as const };
    const session = facts.sessions.get(state.id);
    if (!session) return { kind: 'loading' as const };
    const project = projectRegistry.get(session.project_id);
    if (!project || session.archived || project.archived) return { kind: 'missing' as const };
    const view = findSessionView(session.id);
    return view ? { kind: 'open' as const, view } : { kind: 'loading' as const };
  });
  const view = () => {
    const current = preview();
    return current.kind === 'open' ? current.view : null;
  };
  const workspace = createMemo(() => view()?.workspace);
  const active = () => workspace()?.active() ?? 'conversation';
  createEffect(
    on(workspace, (current) => {
      if (current) revealRight();
    }),
  );
  return (
    <WorkspaceContext.Provider value={() => view()?.workspace}>
      <WorkspaceHeaderMenu workspace={workspace()} value={active()}>
        {(MenuHeader) => (
          <PanelSidebar
            label="看板侧栏"
            value={active()}
            onChange={(value) => workspace()?.select(value)}
            heading={MenuHeader}
            tabs={
              <>
                <PanelTab
                  value="conversation"
                  title="会话"
                  icon={<Icon name="message" />}
                  selected={active() === 'conversation'}
                />
                <Show when={workspace()} keyed>
                  {(current) => <WorkspaceTabs workspace={current} />}
                </Show>
              </>
            }
          >
            <Tabs.Content
              class="workspace-tab-content board-preview"
              value="conversation"
              forceMount
              hidden={active() !== 'conversation'}
            >
              <Show
                when={view()}
                fallback={
                  <div class="board-missing">
                    <Icon name="message" />
                    <p>
                      {preview().kind === 'closed'
                        ? '选择 Agent 查看会话'
                        : preview().kind === 'loading'
                          ? '正在读取会话…'
                          : '找不到该会话。'}
                    </p>
                  </div>
                }
              >
                <SessionPane paneId="preview" target={view} />
              </Show>
            </Tabs.Content>
            <Show when={workspace()} keyed>
              {(current) => <WorkspaceContents workspace={current} selectAgent={actions.previewSession} />}
            </Show>
          </PanelSidebar>
        )}
      </WorkspaceHeaderMenu>
    </WorkspaceContext.Provider>
  );
}
