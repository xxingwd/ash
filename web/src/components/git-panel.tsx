import { Git } from './git';
import { ResourceBrowser } from './resource-browser';
import type { BrowserState } from '../panel-state';

/** A browser owns its change selection, never the application's project directory. */
export function GitPanel(props: { directory: string; path?: string; active: boolean; state: BrowserState }) {
  const details = props.state.details;
  return (
    <ResourceBrowser
      name="git"
      browser={props.state}
      active={props.active}
      empty="选择更改查看差异"
      title={
        <span class="resource-path" title={props.path ?? props.directory}>
          Git 更改
        </span>
      }
      navigation={
        <Git
          state={props.state}
          directory={props.directory}
          root={props.path}
          active={details.path()}
          onOpen={details.select}
        />
      }
    />
  );
}
