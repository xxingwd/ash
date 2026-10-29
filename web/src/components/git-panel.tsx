import { Git } from './git';
import { ResourceBrowser } from './resource-browser';
import type { BrowserState } from '../panel-state';

/** A browser owns its change selection, never the application's project directory. */
export function GitPanel(props: { directory: string; path?: string; active: boolean; state: BrowserState }) {
  const details = props.state.details;
  const [area] = props.state.area;
  const history = () => area() === 'history';
  return (
    <ResourceBrowser
      name="git"
      browser={props.state}
      active={props.active}
      empty={history() ? '选择提交查看差异' : '选择更改查看差异'}
      defaultRatio={history() ? 48 : undefined}
      wideNavigation={history()}
      navigationLabel={history() ? '提交列表' : undefined}
      separatorLabel={history() ? '调整提交列表与差异比例' : undefined}
      title={
        <span class="resource-path" title={props.path ?? props.directory}>
          {history() ? 'Git 历史' : 'Git 更改'}
        </span>
      }
      navigation={
        <Git
          state={props.state}
          directory={props.directory}
          root={props.path}
          active={details.path()}
          activeHash={details.hash()}
          onOpen={details.select}
        />
      }
    />
  );
}
