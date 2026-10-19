import { Show } from 'solid-js';
import { header, ui } from '../store';
import type { PanelInstance, ProjectBinding } from '../panels';
import { AgentPlugin } from './agent-plugin';
import { ExplorerPanel } from './explorer-panel';
import { GitPanel } from './git-panel';
import { SplitPane } from './split-pane';
import { createDetails, ResourceDetails } from './resource-details';
import { PreviewPanel } from './preview-panel';
import { DiffPanel } from './diff-panel';

/** Plugins resolve an explicit source; only this boundary knows about the current project. */
export function PanelContent(props: { panel: PanelInstance; active: boolean }) {
  const spec = props.panel.spec;
  switch (spec.kind) {
    case 'agent':
      return <AgentPlugin source={spec.source} active={props.active} />;
    case 'web':
      return <PreviewPanel target={{ kind: 'url', url: spec.url }} active={props.active} />;
    case 'diff':
      return <DiffPanel target={spec.target} />;
    case 'explorer':
    case 'git': {
      const directory = () => {
        if (spec.source.mode === 'bound') return spec.source.directory;
        header.version();
        return ui.project?.directory;
      };
      return (
        <Show when={directory()} keyed fallback={<p class="resource-empty">选择项目后使用工作区工具。</p>}>
          {(dir) => (
            <Show
              when={spec.kind === 'explorer'}
              fallback={
                <GitContent
                  directory={dir}
                  source={spec.source}
                  active={props.active}
                  storageKey={props.panel.fixed ? undefined : `ash:split:${props.panel.id}`}
                />
              }
            >
              <ExplorerPanel
                directory={dir}
                path={spec.source.mode === 'bound' ? spec.source.path : undefined}
                line={props.panel.spec.kind === 'explorer' ? props.panel.spec.line : undefined}
                active={props.active}
                storageKey={props.panel.fixed ? undefined : `ash:split:${props.panel.id}`}
              />
            </Show>
          )}
        </Show>
      );
    }
  }
}
function GitContent(props: {
  directory: string;
  source: ProjectBinding;
  active: boolean;
  storageKey?: string;
}) {
  const details = createDetails();
  return (
    <SplitPane
      name="git"
      storageKey={props.storageKey}
      navigation={
        <GitPanel
          directory={props.directory}
          root={props.source.mode === 'bound' ? props.source.path : undefined}
          active={details.path()}
          onOpen={details.select}
        />
      }
    >
      <ResourceDetails state={details} active={props.active} empty="选择更改查看差异" />
    </SplitPane>
  );
}
