import { For, Show, type JSX } from 'solid-js';
import { PreviewPanel } from './preview-panel';
import { DiffPanel } from './diff-panel';

import { createDetails } from '../detail-state';
export function ResourceDetails(props: {
  state: ReturnType<typeof createDetails>;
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
                  return (
                    <DiffPanel
                      view={props.state.view(target)}
                      target={target}
                      navigation={props.navigation}
                    />
                  );
                case 'file':
                  return (
                    <PreviewPanel
                      target={target}
                      view={props.state.view(target)}
                      navigation={props.navigation}
                    />
                  );
                case 'url':
                  return <PreviewPanel target={target} navigation={props.navigation} />;
              }
            })()}
          </div>
        )}
      </For>
    </>
  );
}
