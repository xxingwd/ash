import { createDelayedLoading } from '../delayed-loading';
import { createEffect, on, Show } from 'solid-js';
import { createAbortableResource } from '../resource';
import { readPath } from '../workspace-api';
import { Explorer } from './explorer';
import { ResourceBrowser } from './resource-browser';
import type { BrowserState } from '../panel-state';

/** A browser owns its root and selection, never the application's project directory. */
export function ExplorerPanel(props: {
  directory: string;
  path?: string;
  line?: number;
  active: boolean;
  state: BrowserState;
}) {
  const [entry] = createAbortableResource(
    () => (props.path ? { directory: props.directory, path: props.path } : false),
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
      <Show when={!props.path || entry()}>
        <Show when={props.path ? entry() : { path: props.directory, directory: true }} keyed>
          {(initial) => (
            <ExplorerContent
              directory={props.directory}
              initial={initial}
              line={props.line}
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
  directory: string;
  initial: { path: string; directory: boolean };
  line?: number;
  active: boolean;
  state: BrowserState;
}) {
  const root = props.initial.directory
    ? props.initial.path
    : props.initial.path.slice(0, props.initial.path.lastIndexOf('/')) || '/';
  const details = props.state.details;
  if (!details.selected()) {
    const initial = props.initial.directory
      ? undefined
      : { kind: 'file' as const, directory: props.directory, path: props.initial.path, line: props.line };
    if (initial) details.select(initial);
  }
  createEffect(
    on(
      () => props.line,
      (line) => {
        if (!props.initial.directory && line !== undefined)
          details.select({ kind: 'file', directory: props.directory, path: props.initial.path, line });
      },
      { defer: true },
    ),
  );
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
          directory={props.directory}
          root={root}
          active={details.path()}
          onOpen={details.select}
        />
      }
    />
  );
}
