import { For, Show, type JSX } from 'solid-js';
import { PreviewPanel } from './preview-panel';
import { DiffPanel } from './diff-panel';
import { createDetails } from '../detail-state';
import type { PreviewTarget } from '../inspector';

export function ResourceDetails(props: {
  state: ReturnType<typeof createDetails>;
  shown?: PreviewTarget;
  empty: string;
  pending: boolean;
  loading: boolean;
  navigation?: JSX.Element;
}) {
  return (
    <>
      <Show when={props.pending && props.loading}>
        <p class="resource-empty" role="status">
          正在读取资源…
        </p>
      </Show>
      <Show when={!props.shown && !props.pending}>
        <p class="resource-empty">{props.empty}</p>
      </Show>
      <For each={props.state.entries()}>
        {(target) => (
          <DetailEntry
            target={target}
            shown={() => props.shown}
            state={props.state}
            navigation={() => props.navigation}
          />
        )}
      </For>
    </>
  );
}

/** The list item must not read visibility: doing so would remount the open resource. */
function DetailEntry(props: {
  target: PreviewTarget;
  shown: () => PreviewTarget | undefined;
  state: ReturnType<typeof createDetails>;
  navigation: () => JSX.Element | undefined;
}) {
  const visible = () => props.shown() === props.target;
  const view = props.state.view(props.target);
  let content: JSX.Element;
  switch (props.target.kind) {
    case 'git':
    case 'edit':
    case 'commit':
      content = <DiffPanel view={view} target={props.target} navigation={props.navigation()} />;
      break;
    case 'file':
      content = <PreviewPanel target={props.target} view={view} navigation={props.navigation()} />;
      break;
    case 'url':
      content = <PreviewPanel target={props.target} navigation={props.navigation()} />;
      break;
  }
  return (
    <div class="resource-detail" hidden={!visible()}>
      {content}
    </div>
  );
}
