import { Git } from './git';
import { ResourceBrowser } from './resource-browser';
import { createDetails } from './resource-details';

/** A browser owns its change selection, never the application's project directory. */
export function GitPanel(props: { directory: string; path?: string; active: boolean; storageKey?: string }) {
  const details = createDetails();
  return (
    <ResourceBrowser
      name="git"
      storageKey={props.storageKey}
      state={details}
      active={props.active}
      empty="选择更改查看差异"
      title={
        <span class="resource-path" title={props.path ?? props.directory}>
          Git 更改
        </span>
      }
      navigation={
        <Git directory={props.directory} root={props.path} active={details.path()} onOpen={details.select} />
      }
    />
  );
}
