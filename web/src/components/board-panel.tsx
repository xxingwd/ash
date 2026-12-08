import { Tabs } from '@kobalte/core/tabs';
import { createEffect, createMemo, on, Show } from 'solid-js';
import { actions } from '../actions';
import { createDelayedLoading } from '../delayed-loading';
import { revealRight } from '../layout';
import { boardPreview, facts, header, previewView, projectRegistry } from '../store';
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
    if (state.kind === 'missing') return { kind: 'missing' as const, failed: state.failed };
    const view = previewView();
    const session = state.kind === 'session' ? facts.sessions.get(state.id) : null;
    if (state.kind === 'session' && !session && !view) return { kind: 'loading' as const };
    const projectId = state.kind === 'project' ? state.id : (view?.projectId ?? session?.project_id);
    const project = projectId ? (projectRegistry.get(projectId) ?? view?.project) : null;
    if (project?.archived || session?.archived) return { kind: 'missing' as const };
    if (!project && state.kind === 'project' && !view) return { kind: 'loading' as const };
    return view ? { kind: 'open' as const, view } : { kind: 'loading' as const };
  });
  const loading = createDelayedLoading(() => preview().kind === 'loading');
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
                  <Show when={preview().kind !== 'loading' || loading()}>
                    <div class="board-missing">
                      <Icon name="message" />
                      <p>
                        {preview().kind === 'closed'
                          ? '选择 Agent 查看会话'
                          : preview().kind === 'loading'
                            ? '正在读取会话…'
                            : preview().failed
                              ? '无法加载预览，请稍后重试。'
                              : '找不到该会话或项目。'}
                      </p>
                    </div>
                  </Show>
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
