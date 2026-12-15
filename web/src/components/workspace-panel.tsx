import { Tabs } from '@kobalte/core/tabs';
import { createEffect, createMemo, For, onCleanup, onMount, Show, type JSX } from 'solid-js';
import { PanelSidebar } from './panel-sidebar';
import { panelTitle, panelDescription, type Workspace, type PanelInstance } from '../panels';
import { collapsed } from '../layout';
import { drawer } from '../overlays';
import { createMediaQuery } from '../media';
import { PanelContent } from './panel-plugins';
import { PanelTab } from './panel-tab';
import { Icon } from './icon';
import { FileIcon } from './file-icon';
import { WorkspaceHeaderMenu } from './workspace-menu';
import { createListMotion } from '../list-motion';
import { ObservedAgentOverview, type ObservedAgentInfo } from './observed-agent-overview';
import { PinnedAgentOverview } from './pinned-agent-overview';
import type { SessionWorkspace } from '../session-workspace';

function PanelIcon(props: { panel: PanelInstance }) {
  const spec = props.panel.spec;
  if (spec.kind === 'web') return <Icon name="web" />;
  if (spec.kind === 'explorer' && spec.path) return <FileIcon path={spec.path} />;
  return <Icon name={spec.kind === 'agent' ? 'info' : spec.kind === 'explorer' ? 'folder' : 'git'} />;
}

/** The host owns tab lifecycle; content and resource state belong to each plugin instance. */
export function WorkspacePanel(
  props: { workspace: Workspace } & (
    | { info?: never }
    | { info: ObservedAgentInfo; source: SessionWorkspace }
  ),
) {
  const info = 'info' in props ? props.info : undefined;
  const workspace = props.workspace;
  // The board's conversation tab belongs to its layout, not the resource list.
  if (!workspace.find(workspace.active())) workspace.select('info');
  return (
    <WorkspaceHeaderMenu workspace={workspace} value={workspace.active()}>
      {(MenuHeader) => (
        <PanelSidebar
          label="工作区侧栏"
          value={workspace.active()}
          onChange={workspace.select}
          heading={MenuHeader}
          tabs={<WorkspaceTabs workspace={workspace} />}
        >
          <WorkspaceContents
            workspace={workspace}
            agentSource={'source' in props ? props.source : undefined}
            selectAgent={info?.select}
            renderInfo={
              info &&
              (() => (
                <ObservedAgentOverview
                  {...info}
                  pin={(id, name) => workspace.open({ kind: 'agent', sessionId: id, name })}
                />
              ))
            }
          />
        </PanelSidebar>
      )}
    </WorkspaceHeaderMenu>
  );
}

/** Resource tabs are shared by the session and board sidebars. */
export function WorkspaceTabs(props: { workspace: Workspace }) {
  const workspace = props.workspace;
  let anchor: HTMLDivElement | undefined;
  const motion = createListMotion(
    () => anchor?.parentElement ?? undefined,
    (node) => node.dataset.tabValue!,
  );
  onCleanup(() => motion.dispose());
  onMount(() => {
    const list = anchor?.parentElement;
    if (!list) return;
    let size: string | undefined;
    const observer = new ResizeObserver(([entry]) => {
      const next = `${entry.contentRect.width}/${entry.contentRect.height}`;
      if (size !== undefined && next !== size) motion.cancel();
      size = next;
    });
    observer.observe(list);
    onCleanup(motion.bind(list));
    list.addEventListener('keydown', motion.cancel);
    onCleanup(() => {
      observer.disconnect();
      list.removeEventListener('keydown', motion.cancel);
    });
  });
  const ids = createMemo(() => {
    const ids = workspace.panels().map((panel) => panel.id);
    // Measure before For reconciles; the fixed information tab anchors this workspace's list.
    motion.beforeUpdate(workspace, ids);
    return ids;
  });
  return (
    <For each={ids()}>
      {(id) => {
        const panel = () => workspace.find(id)!;
        return (
          <PanelTab
            ref={(node) => {
              if (id === 'info') anchor = node;
            }}
            value={id}
            title={panelTitle(panel())}
            description={panelDescription(panel())}
            icon={<PanelIcon panel={panel()} />}
            selected={workspace.active() === id}
            close={panel().fixed ? undefined : () => workspace.close(id)}
          />
        );
      }}
    </For>
  );
}

export function WorkspaceContents(props: {
  workspace: Workspace;
  selectAgent?: (id: string) => void;
  agentSource?: SessionWorkspace;
  renderInfo?: () => JSX.Element;
}) {
  const workspace = props.workspace;
  const desktop = createMediaQuery('(min-width: 1051px)');
  const visible = () => (desktop() ? !collapsed().right : drawer() === 'agents');
  createEffect(() => {
    if (visible()) workspace.find(workspace.active())?.opened[1](true);
  });
  return (
    <For each={workspace.panels().map((panel) => panel.id)}>
      {(id) => {
        const panel = () => workspace.find(id)!;
        return (
          <Tabs.Content
            class="workspace-tab-content"
            classList={{ 'standalone-preview': !panel().fixed }}
            value={id}
            forceMount
            hidden={workspace.active() !== id}
          >
            <Show when={panel().opened[0]()}>
              {id === 'info' && props.renderInfo ? (
                props.renderInfo()
              ) : props.agentSource && panel().spec.kind === 'agent' && !panel().fixed ? (
                <PinnedAgentOverview
                  source={props.agentSource}
                  id={(panel().spec as Extract<PanelInstance['spec'], { kind: 'agent' }>).sessionId!}
                  active={visible() && workspace.active() === id}
                  select={(target) => props.selectAgent?.(target)}
                  pin={(id, name) => workspace.open({ kind: 'agent', sessionId: id, name })}
                />
              ) : (
                <PanelContent panel={panel()} active={visible() && workspace.active() === id} />
              )}
            </Show>
          </Tabs.Content>
        );
      }}
    </For>
  );
}
