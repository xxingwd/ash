import { createDelayedLoading } from '../delayed-loading';
import { createEffect, createMemo, on, Show } from 'solid-js';
import { createAbortableResource } from '../resource';
import { readPath } from '../workspace-api';
import { Explorer } from './explorer';
import { ResourceBrowser } from './resource-browser';
import type { BrowserState } from '../panel-state';
import type { PanelSpec } from '../panels';

type ExplorerRequest = Extract<PanelSpec, { kind: 'explorer' }>;

/** A browser owns its root and selection, never the application's project directory. */
export function ExplorerPanel(props: { request: ExplorerRequest; active: boolean; state: BrowserState }) {
  // The panel identity fixes the file. Each link click supplies a fresh navigation request.
  const { directory, path } = props.request;
  const [entry] = createAbortableResource(
    () => (path ? { directory, path } : false),
    (source, signal) => readPath(source.directory, source.path, signal),
  );
  const initialLoading = createDelayedLoading(() => entry.loading);
  return (
    <Show
      when={!entry.error}
      fallback={
        <p class="resource-error" role="alert">
          {entry.error?.message}
        </p>
      }
    >
      <Show when={initialLoading()}>
        <p class="resource-empty" role="status">
          正在读取路径…
        </p>
      </Show>
      <Show when={!path || entry()}>
        <Show when={path ? entry() : { path: directory, directory: true }} keyed>
          {(initial) => (
            <ExplorerContent
              request={props.request}
              initial={initial}
              active={props.active}
              state={props.state}
            />
          )}
        </Show>
      </Show>
    </Show>
  );
}
function ExplorerContent(props: {
  request: ExplorerRequest;
  initial: { path: string; directory: boolean };
  active: boolean;
  state: BrowserState;
}) {
  const root = props.initial.directory
    ? props.initial.path
    : props.initial.path.slice(0, props.initial.path.lastIndexOf('/')) || '/';
  const details = props.state.details;
  const { directory } = props.request;
  if (!props.initial.directory) {
    const request = createMemo(() => props.request);
    createEffect(
      on(request, ({ line }) => details.select({ kind: 'file', directory, path: props.initial.path, line }), {
        defer: !!details.selected(),
      }),
    );
  }
  return (
    <ResourceBrowser
      name="files"
      initialTreeVisible={props.initial.directory}
      browser={props.state}
      active={props.active}
      empty="选择文件查看内容"
      title={
        <span class="resource-path" title={root}>
          {root.split('/').filter(Boolean).at(-1) || '/'}
        </span>
      }
      navigation={
        <Explorer
          state={props.state}
          directory={directory}
          root={root}
          active={details.path()}
          onOpen={details.select}
        />
      }
    />
  );
}
