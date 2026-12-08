import { createDelayedLoading } from '../delayed-loading';
import { ResourceHeader } from './resource-header';
import { IconButton } from './icon-button';
import { ListCollapse } from 'lucide-solid';
import { createEffect, createMemo, createSignal, untrack, onCleanup, Show } from 'solid-js';
import { readTree } from '../workspace-api';
import { flattenTree, type TreeRow } from '../file-tree';
import type { PreviewTarget } from '../inspector';
import { FileTree } from './file-tree';
import type { BrowserState } from '../panel-state';
import { Icon } from './icon';

export function Explorer(props: {
  directory: string;
  state: BrowserState;
  root?: string;
  active?: string;
  onOpen: (target: Extract<PreviewTarget, { kind: 'file' }>) => void;
}) {
  const [trees, setTrees] = props.state.trees;
  const [expanded, setExpanded] = props.state.expanded;
  const [requests, setRequests] = createSignal(new Map<string, AbortController>());
  const [error, setError] = createSignal('');
  onCleanup(() => requests().forEach((request) => request.abort()));
  const load = async (path: string) => {
    untrack(requests).get(path)?.abort();
    const request = new AbortController();
    setRequests((previous) => new Map(previous).set(path, request));
    try {
      const tree = await readTree(props.directory, path || props.root || '', request.signal);
      if (!request.signal.aborted) setTrees((previous) => new Map(previous).set(path, tree));
    } catch (cause) {
      if (!request.signal.aborted) setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (untrack(requests).get(path) === request) {
        setRequests((previous) => {
          const next = new Map(previous);
          next.delete(path);
          return next;
        });
      }
    }
  };
  createEffect(() => {
    for (const path of new Set(['', ...untrack(expanded)])) void load(path);
  });
  const initialLoading = createDelayedLoading(() => requests().has('') && !trees().has(''));
  const pendingFolder = createMemo(() =>
    [...requests().keys()].find((path) => !!path && expanded().has(path) && !trees().has(path)),
  );
  const folderLoading = createDelayedLoading(() => !!pendingFolder());
  const rows = createMemo(() => flattenTree('', (path) => trees().get(path)?.entries ?? [], expanded()));
  const toggle = (row: TreeRow) => {
    setExpanded((previous) => {
      const next = new Set(previous);
      if (next.has(row.path)) next.delete(row.path);
      else next.add(row.path);
      return next;
    });
    if (expanded().has(row.path) && !trees().has(row.path) && !requests().has(row.path)) void load(row.path);
  };
  const refresh = () => {
    setError('');
    for (const path of new Set(['', ...expanded()])) void load(path);
  };
  return (
    <div class="resource-pane">
      <ResourceHeader
        actions={
          <>
            <IconButton
              class="icon-button"
              aria-label="折叠所有文件夹"
              tooltip="折叠所有文件夹"
              disabled={!expanded().size}
              onClick={() => setExpanded(new Set())}
            >
              <ListCollapse />
            </IconButton>
            <IconButton
              class="icon-button"
              aria-label="刷新文件列表"
              tooltip="刷新文件列表"
              disabled={requests().size > 0}
              aria-busy={requests().has('')}
              onClick={refresh}
            >
              <Icon name="refresh" />
            </IconButton>
          </>
        }
      >
        <span class="resource-path" title={props.root || props.directory}>
          {(props.root || props.directory).split('/').filter(Boolean).at(-1)}
        </span>
      </ResourceHeader>
      <Show when={error()}>
        <p class="resource-error" role="alert">
          {error()}
        </p>
      </Show>
      <Show when={initialLoading()}>
        <p class="resource-empty" role="status">
          正在读取文件列表…
        </p>
      </Show>
      <Show when={folderLoading()}>
        <p class="resource-empty" role="status">
          正在读取文件夹：{pendingFolder()}
        </p>
      </Show>
      <Show when={trees().has('')}>
        <Show when={rows().length} fallback={<p class="resource-empty">空文件夹</p>}>
          <FileTree
            rows={rows()}
            active={props.active}
            label="项目文件"
            directory={props.directory}
            onToggle={toggle}
            onOpen={(row) => {
              props.onOpen({ kind: 'file', directory: props.directory, path: row.path });
            }}
          />
        </Show>
        <Show when={[...trees()].some(([path, tree]) => tree.truncated && (!path || expanded().has(path)))}>
          <p class="resource-empty">大文件夹仅显示前 1000 项。</p>
        </Show>
      </Show>
    </div>
  );
}
