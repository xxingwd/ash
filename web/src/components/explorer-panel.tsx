import { ResourceHeader } from './resource-header';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { FolderTree } from 'lucide-solid';
import { createEffect, createSignal, on, Show } from 'solid-js';
import { createAbortableResource } from '../resource';
import { readPath } from '../workspace-api';
import { Explorer } from './explorer';
import { SplitPane } from './split-pane';
import { createDetails, ResourceDetails } from './resource-details';
import { Spinner } from './icon';

/** A browser owns its root and selection, never the application's project directory. */
export function ExplorerPanel(props: {
  directory: string;
  path?: string;
  line?: number;
  active: boolean;
  storageKey?: string;
}) {
  const [entry] = createAbortableResource(
    () => (props.path ? { directory: props.directory, path: props.path } : false),
    (source, signal) => readPath(source.directory, source.path, signal),
  );
  return (
    <Show
      when={!entry.error}
      fallback={
        <p class="resource-error" role="alert">
          {entry.error?.message}
        </p>
      }
    >
      <Show
        when={!props.path || entry()}
        fallback={
          <p class="resource-empty">
            <Spinner /> 正在读取路径…
          </p>
        }
      >
        <Show when={props.path ? entry() : { path: props.directory, directory: true }} keyed>
          {(initial) => (
            <ExplorerContent
              directory={props.directory}
              initial={initial}
              line={props.line}
              active={props.active}
              storageKey={props.storageKey}
              independent={!!props.path}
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
  storageKey?: string;
  independent: boolean;
}) {
  const root = props.initial.directory
    ? props.initial.path
    : props.initial.path.slice(0, props.initial.path.lastIndexOf('/')) || '/';
  const [treeVisible, setTreeVisible] = createSignal(props.initial.directory);
  const [treeOpened, setTreeOpened] = createSignal(props.initial.directory);
  createEffect(() => {
    if (treeVisible()) setTreeOpened(true);
  });
  const details = createDetails(
    props.initial.directory
      ? undefined
      : { kind: 'file', directory: props.directory, path: props.initial.path, line: props.line },
  );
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
  const toggle = () => (
    <ToggleButton
      class="icon-button"
      pressed={treeVisible()}
      onChange={setTreeVisible}
      aria-label="显示文件树"
      title={treeVisible() ? '隐藏文件树' : '显示文件树'}
    >
      <FolderTree />
    </ToggleButton>
  );
  return (
    <SplitPane
      name="files"
      storageKey={props.storageKey}
      collapsed={!treeVisible()}
      navigation={
        <Show when={treeOpened()}>
          <Explorer directory={props.directory} root={root} active={details.path()} onOpen={details.select} />
        </Show>
      }
    >
      <Show when={props.independent && !details.selected()}>
        <ResourceHeader actions={toggle()}>
          <span class="resource-path" title={root}>
            {root.split('/').filter(Boolean).at(-1) || '/'}
          </span>
        </ResourceHeader>
      </Show>
      <ResourceDetails
        state={details}
        active={props.active}
        empty="选择文件查看内容"
        navigation={props.independent ? toggle() : undefined}
      />
    </SplitPane>
  );
}
