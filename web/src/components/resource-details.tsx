import { For, Show, type JSX } from 'solid-js';
import { PreviewPanel } from './preview-panel';
import { DiffPanel } from './diff-panel';

export { createDetails } from '../detail-state';
import { createDetails } from '../detail-state';
export function ResourceDetails(props: {
  state: ReturnType<typeof createDetails>;
  active: boolean;
  empty: string;
  navigation?: JSX.Element;
}) {
  return (
    <>
      <Show when={!props.state.selected()}>
        <p class="resource-empty">{props.empty}</p>
      </Show>
      <For each={props.state.entries()}>
        {(target) => (
          <div class="resource-detail" hidden={props.state.selected() !== target}>
            {(() => {
              switch (target.kind) {
                case 'git':
                case 'edit':
                  return <DiffPanel target={target} navigation={props.navigation} />;
                case 'file':
                case 'url':
                  return (
                    <PreviewPanel
                      target={target}
                      navigation={props.navigation}
                      active={props.active && props.state.selected() === target}
                    />
                  );
              }
            })()}
          </div>
        )}
      </For>
    </>
  );
}
